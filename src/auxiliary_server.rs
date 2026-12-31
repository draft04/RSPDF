//! IPC server side of the PDFium auxiliary process.
//!
//! The server owns at most one open document. It verifies and loads PDFium
//! before acknowledging a handshake. It accepts no paths for writing: SaveAs returns
//! PDF bytes to the owner, which performs its own transactional publish.

use crate::auxiliary_protocol::{
    ErrorCode, HEADER_SIZE, MAX_PAYLOAD, MessageType, PayloadReader, PayloadWriter, decode_header,
    encode_header, write_text_page,
};
use crate::engine::{
    AnnotationColor, AnnotationKind, AnnotationStroke, Cancellation, MAX_IMAGE_BYTES,
    MAX_OBJECT_TEXT_CHARS, MAX_PAGE_OBJECTS, MAX_STROKE_PATHS, MAX_STROKE_POINTS, MAX_STROKE_WIDTH,
    MIN_STROKE_WIDTH, PageObjectInfo, PdfDocument, PdfEngine, PdfError,
};
use crate::engine::{ObjectLayers, TextStyleEdit};
use crate::native_pdfium::{NativeDocument, NativeEngine};
use crate::text::TextRect;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;

/// Runs the auxiliary protocol over `reader` and `writer` until EOF, a
/// shutdown request or a protocol error. The DLL is verified before serving.
pub fn serve(dll: PathBuf, mut reader: impl Read, mut writer: impl Write) -> Result<(), String> {
    serve_inner(dll, &mut reader, &mut writer, None, false)
}

/// Serves IPC v13 for the single document transferred to the local sandbox probe.
pub fn serve_inherited(
    dll: PathBuf,
    mut reader: impl Read,
    mut writer: impl Write,
    file: std::fs::File,
) -> Result<(), String> {
    serve_inner(dll, &mut reader, &mut writer, Some(file), false)
}

/// Serves the handle-only contract over pipes owned by the launching parent.
pub fn serve_container(
    dll: PathBuf,
    mut reader: impl Read,
    mut writer: impl Write,
) -> Result<(), String> {
    serve_inner(dll, &mut reader, &mut writer, None, true)
}

fn serve_inner(
    dll: PathBuf,
    reader: &mut impl Read,
    writer: &mut impl Write,
    file: Option<std::fs::File>,
    container: bool,
) -> Result<(), String> {
    let engine = NativeEngine::new(dll);
    let runtime = engine.prepare();
    let mut server = Server::new(engine);
    server.inherited = file;
    server.container = container;
    loop {
        let mut header = [0u8; HEADER_SIZE];
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(format!("IPC read header: {error}")),
        }
        let (kind, length) = decode_header(&header)?;
        let mut payload = vec![0u8; length];
        if length > 0
            && let Err(error) = reader.read_exact(&mut payload)
        {
            if kind == MessageType::OpenDocument {
                crate::engine::clear_secret(&mut payload);
            }
            return Err(format!("IPC read payload: {error}"));
        }
        let response = match &runtime {
            Ok(_) => server.handle(kind, &payload),
            Err(error) => PayloadWriter::error(ErrorCode::Backend, &error.to_string()).into_vec(),
        };
        if kind == MessageType::OpenDocument {
            crate::engine::clear_secret(&mut payload);
        }
        if response.len() > MAX_PAYLOAD {
            return Err("IPC response exceeds payload limit".into());
        }
        let header = encode_header(kind, response.len())?;
        writer
            .write_all(&header)
            .and_then(|()| writer.write_all(&response))
            .and_then(|()| writer.flush())
            .map_err(|error| format!("IPC write response: {error}"))?;
        if let Err(error) = &runtime {
            return Err(error.to_string());
        }
        if kind == MessageType::Shutdown {
            return Ok(());
        }
    }
}

struct Server {
    engine: NativeEngine,
    document: Option<NativeDocument>,
    inherited: Option<std::fs::File>,
    container: bool,
    open_sequence: u64,
    rendered: bool,
}

impl Server {
    fn new(engine: NativeEngine) -> Self {
        Self {
            engine,
            document: None,
            inherited: None,
            container: false,
            open_sequence: 0,
            rendered: false,
        }
    }

    fn handle(&mut self, kind: MessageType, payload: &[u8]) -> Vec<u8> {
        let result = match kind {
            MessageType::Shutdown => Ok(PayloadWriter::ok().into_vec()),
            MessageType::Handshake => {
                let mut reader = PayloadReader::new(payload);
                match reader.finish() {
                    Ok(()) => Ok(PayloadWriter::ok().into_vec()),
                    Err(error) => Err((ErrorCode::InvalidDocument, error)),
                }
            }
            _ => match self.dispatch(kind, payload) {
                Ok(writer) => Ok(writer.into_vec()),
                Err(error) => {
                    let (code, message) = encode_error(&error);
                    Ok(PayloadWriter::error(code, &message).into_vec())
                }
            },
        };
        match result {
            Ok(response) => response,
            Err((code, message)) => PayloadWriter::error(code, &message).into_vec(),
        }
    }

    fn dispatch(
        &mut self,
        kind: MessageType,
        payload: &[u8],
    ) -> Result<PayloadWriter, RequestError> {
        if self.inherited.is_some()
            && !matches!(
                kind,
                MessageType::OpenDocument
                    | MessageType::CloseDocument
                    | MessageType::GetPageCount
                    | MessageType::GetPageDimensions
                    | MessageType::RenderPage
            )
        {
            return Err(RequestError::from(PdfError::Unsupported));
        }
        let mut reader = PayloadReader::new(payload);
        let cancel = Cancellation::default();
        match kind {
            MessageType::OpenDocument => {
                let granted = if self.container {
                    let sequence = reader.u64().map_err(RequestError::protocol)?;
                    let handle = reader.u64().map_err(RequestError::protocol)?;
                    if sequence <= self.open_sequence {
                        return Err(RequestError::invalid("Stale document grant"));
                    }
                    self.open_sequence = sequence;
                    Some(granted_file(handle).map_err(RequestError::from)?)
                } else {
                    None
                };
                let path = if self.container {
                    PathBuf::new()
                } else {
                    reader.path().map_err(RequestError::protocol)?
                };
                let bytes = reader.rest();
                self.document = None;
                let password = if bytes.is_empty() {
                    None
                } else {
                    if bytes.len() > crate::engine::Password::MAX_BYTES + 1 {
                        return Err(RequestError::invalid("Invalid password payload"));
                    }
                    Some(
                        std::ffi::CStr::from_bytes_with_nul(bytes)
                            .map_err(|_| RequestError::invalid("Invalid password payload"))?,
                    )
                };
                let document = if let Some(file) = granted {
                    self.engine.open_read_handle(file, password, &cancel)
                } else if let Some(file) = &mut self.inherited {
                    use std::io::Seek;
                    if path != std::path::Path::new("authorized.pdf") {
                        return Err(RequestError::from(PdfError::Access(
                            "AppContainer probe accepts only the inherited document".into(),
                        )));
                    }
                    file.rewind()
                        .map_err(|error| PdfError::Access(error.to_string()))
                        .and_then(|()| {
                            file.try_clone()
                                .map_err(|error| PdfError::Access(error.to_string()))
                        })
                        .and_then(|file| self.engine.open_read_handle(file, password, &cancel))
                } else if let Some(password) = password {
                    self.engine.open_with_password(&path, password, &cancel)
                } else {
                    self.engine.open(&path, &cancel)
                }
                .map_err(RequestError::from)?;
                let info = document_info_inner(&document, self.inherited.is_some());
                self.document = Some(document);
                Ok(info)
            }
            MessageType::CloseDocument => {
                reader.finish().map_err(RequestError::protocol)?;
                self.document = None;
                Ok(PayloadWriter::ok())
            }
            MessageType::GetCapabilities => {
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                Ok(document_info(document))
            }
            MessageType::GetPageCount => {
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let mut writer = PayloadWriter::ok();
                writer.u32(document.page_count().unwrap_or(0));
                Ok(writer)
            }
            MessageType::GetPageDimensions => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let dimensions = document
                    .page_dimensions(page, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.f64(dimensions.width_points);
                writer.f64(dimensions.height_points);
                Ok(writer)
            }
            MessageType::RenderPage => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let width = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let first = !self.rendered;
                let document = self.require_document()?;
                if first {
                    crate::startup_trace::mark("aux_first_render_begin");
                }
                let frame = document
                    .render_at_width(page, width, &cancel)
                    .map_err(RequestError::from)?;
                if first {
                    self.rendered = true;
                    crate::startup_trace::mark("aux_first_render_end");
                }
                let expected = (frame.width as usize)
                    .checked_mul(frame.height as usize)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| RequestError::backend("Invalid render dimensions"))?;
                if frame.pixels.len() != expected
                    || expected > MAX_PAYLOAD - 32
                    || frame.width <= 0
                    || frame.height <= 0
                {
                    return Err(RequestError::backend("Invalid render pixel buffer"));
                }
                let mut writer = PayloadWriter::ok();
                writer
                    .u32(frame.page)
                    .u32(frame.count)
                    .i32(frame.width)
                    .i32(frame.height)
                    .bytes(&frame.pixels);
                Ok(writer)
            }
            MessageType::RenderForExport => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let dpi = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let frame = document
                    .render_for_export(page, dpi, &cancel)
                    .map_err(RequestError::from)?;
                let expected = (frame.width as usize)
                    .checked_mul(frame.height as usize)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| RequestError::backend("Invalid export dimensions"))?;
                if frame.pixels.len() != expected
                    || expected > MAX_PAYLOAD - 32
                    || frame.width <= 0
                    || frame.height <= 0
                {
                    return Err(RequestError::backend("Invalid export pixel buffer"));
                }
                let mut writer = PayloadWriter::ok();
                writer
                    .u32(frame.page)
                    .u32(frame.count)
                    .i32(frame.width)
                    .i32(frame.height)
                    .bytes(&frame.pixels);
                Ok(writer)
            }
            MessageType::ExtractText => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let text = document
                    .extract_text(page, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.string(&text);
                Ok(writer)
            }
            MessageType::GetTextPage => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let text = document
                    .text_page(page, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                write_text_page(&mut writer, &text);
                Ok(writer)
            }
            MessageType::GetPageRotation => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let rotation = document
                    .page_rotation(page, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.u8(rotation);
                Ok(writer)
            }
            MessageType::SetPageRotation => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let rotation = reader.u8().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .set_page_rotation(page, rotation, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::MovePages => {
                let indices = reader.indices().map_err(RequestError::protocol)?;
                let dest = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .move_pages(&indices, dest, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::DeletePages => {
                let indices = reader.indices().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .delete_pages(&indices, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::InsertBlankPage => {
                let index = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .insert_blank_page(index, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::DuplicatePage => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let dest = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .duplicate_page(page, dest, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::ImportPages => {
                let (file, source) = if self.container {
                    let sequence = reader.u64().map_err(RequestError::protocol)?;
                    let raw = reader.u64().map_err(RequestError::protocol)?;
                    let file = granted_file(raw).map_err(RequestError::from)?;
                    if sequence != self.open_sequence {
                        return Err(RequestError::invalid("Stale import grant"));
                    }
                    (Some(file), PathBuf::new())
                } else {
                    (None, reader.path().map_err(RequestError::protocol)?)
                };
                let selection = reader.u8().map_err(RequestError::protocol)?;
                let indices = match selection {
                    0 => None,
                    1 => Some(reader.indices().map_err(RequestError::protocol)?),
                    2 => None,
                    _ => return Err(RequestError::protocol("Invalid ImportPages flag")),
                };
                let range = if selection == 2 {
                    Some(reader.string().map_err(RequestError::protocol)?)
                } else {
                    None
                };
                let dest = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                if let Some(file) = file {
                    document.import_read_file(
                        file,
                        range.as_deref(),
                        indices.as_deref(),
                        dest,
                        &cancel,
                    )
                } else {
                    document.import_pages(
                        &source,
                        range.as_deref(),
                        indices.as_deref(),
                        dest,
                        &cancel,
                    )
                }
                .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::SaveAs => {
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let mut buffer = LimitedBuffer::new(MAX_PAYLOAD - 16);
                document
                    .save_as_copy(&mut buffer, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.bytes(&buffer.into_bytes());
                Ok(writer)
            }
            MessageType::CombinePages => {
                let count = reader.u32().map_err(RequestError::protocol)?;
                if count == 0 || count > 64 {
                    return Err(RequestError {
                        code: ErrorCode::InvalidPage,
                        message: "Invalid combination source count".into(),
                    });
                }
                let mut buffer = LimitedBuffer::new(MAX_PAYLOAD - 16);
                if self.container {
                    let mut files = Vec::with_capacity(count as usize);
                    let mut seen = std::collections::HashSet::with_capacity(count as usize);
                    for _ in 0..count {
                        let raw = reader.u64().map_err(RequestError::protocol)?;
                        if !seen.insert(raw) {
                            return Err(RequestError::invalid("Duplicate combination grant"));
                        }
                        files.push(granted_file(raw).map_err(RequestError::from)?);
                    }
                    let mut selections = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        selections.push(reader.indices().map_err(RequestError::protocol)?);
                    }
                    reader.finish().map_err(RequestError::protocol)?;
                    self.engine
                        .combine_documents(
                            files.into_iter().zip(&selections).map(|(file, indices)| {
                                (
                                    self.engine.open_read_handle(file, None, &cancel),
                                    indices.as_slice(),
                                )
                            }),
                            &mut buffer,
                            &cancel,
                        )
                        .map_err(RequestError::from)?;
                } else {
                    let mut sources = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        let path = reader.path().map_err(RequestError::protocol)?;
                        let indices = reader.indices().map_err(RequestError::protocol)?;
                        sources.push((path, indices));
                    }
                    reader.finish().map_err(RequestError::protocol)?;
                    self.engine
                        .combine(&sources, &mut buffer, &cancel)
                        .map_err(RequestError::from)?;
                }
                let mut writer = PayloadWriter::ok();
                writer.bytes(&buffer.into_bytes());
                Ok(writer)
            }
            MessageType::ExtractPages => {
                let indices = reader.indices().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let mut buffer = LimitedBuffer::new(MAX_PAYLOAD - 16);
                document
                    .extract_pages(&indices, &mut buffer, &cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.bytes(&buffer.into_bytes());
                Ok(writer)
            }
            MessageType::AddAnnotation => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let kind = reader.u8().map_err(RequestError::protocol)?;
                let kind = AnnotationKind::from_u8(kind)
                    .ok_or_else(|| RequestError::invalid("Unknown annotation type"))?;
                let red = reader.u8().map_err(RequestError::protocol)?;
                let green = reader.u8().map_err(RequestError::protocol)?;
                let blue = reader.u8().map_err(RequestError::protocol)?;
                let alpha = reader.u8().map_err(RequestError::protocol)?;
                let count = reader.u32().map_err(RequestError::protocol)?;
                if count > 512 {
                    return Err(RequestError::invalid("Too many annotation rectangles"));
                }
                let mut rects = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    let left = reader.f64().map_err(RequestError::protocol)?;
                    let top = reader.f64().map_err(RequestError::protocol)?;
                    let right = reader.f64().map_err(RequestError::protocol)?;
                    let bottom = reader.f64().map_err(RequestError::protocol)?;
                    rects.push(TextRect {
                        left,
                        top,
                        right,
                        bottom,
                    });
                }
                let has_contents = reader.u8().map_err(RequestError::protocol)?;
                let contents = if has_contents != 0 {
                    Some(reader.string().map_err(RequestError::protocol)?)
                } else {
                    None
                };
                let has_stroke = reader.u8().map_err(RequestError::protocol)?;
                let stroke = if has_stroke != 0 {
                    let width = reader.f64().map_err(RequestError::protocol)? as f32;
                    let path_count = reader.u32().map_err(RequestError::protocol)? as usize;
                    if path_count > MAX_STROKE_PATHS {
                        return Err(RequestError::invalid("Invalid stroke path count"));
                    }
                    let mut paths = Vec::with_capacity(path_count);
                    let mut total = 0usize;
                    for _ in 0..path_count {
                        let count = reader.u32().map_err(RequestError::protocol)? as usize;
                        if !(2..=MAX_STROKE_POINTS).contains(&count) {
                            return Err(RequestError::invalid("Invalid stroke point count"));
                        }
                        total = total.saturating_add(count);
                        if total > MAX_STROKE_POINTS {
                            return Err(RequestError::invalid("Too many stroke points"));
                        }
                        if count * 16 > reader.remaining() {
                            return Err(RequestError::protocol("Stroke exceeds payload"));
                        }
                        let mut path = Vec::with_capacity(count);
                        for _ in 0..count {
                            let x = reader.f64().map_err(RequestError::protocol)?;
                            let y = reader.f64().map_err(RequestError::protocol)?;
                            path.push((x, y));
                        }
                        paths.push(path);
                    }
                    Some(AnnotationStroke { width, paths })
                } else {
                    None
                };
                reader.finish().map_err(RequestError::protocol)?;
                if !AnnotationStroke::valid_for(kind, stroke.as_ref()) {
                    return Err(RequestError::invalid("Invalid stroke annotation"));
                }
                let document = self.require_document()?;
                document
                    .add_annotation(
                        page,
                        kind,
                        AnnotationColor {
                            red,
                            green,
                            blue,
                            alpha,
                        },
                        &rects,
                        contents.as_deref(),
                        stroke.as_ref(),
                        &cancel,
                    )
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::ListAnnotations => {
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let items = document
                    .list_annotations(&cancel)
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.u32(items.len() as u32);
                for item in items {
                    writer
                        .u32(item.page)
                        .u32(item.index)
                        .u8(item.kind as u8)
                        .u8(item.color.red)
                        .u8(item.color.green)
                        .u8(item.color.blue)
                        .u8(item.color.alpha)
                        .f64(item.rect.left)
                        .f64(item.rect.top)
                        .f64(item.rect.right)
                        .f64(item.rect.bottom)
                        .f64(f64::from(item.width.unwrap_or(0.0)))
                        .string(&item.contents);
                }
                Ok(writer)
            }
            MessageType::UpdateAnnotation => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let has_color = reader.u8().map_err(RequestError::protocol)?;
                let red = reader.u8().map_err(RequestError::protocol)?;
                let green = reader.u8().map_err(RequestError::protocol)?;
                let blue = reader.u8().map_err(RequestError::protocol)?;
                let alpha = reader.u8().map_err(RequestError::protocol)?;
                let has_contents = reader.u8().map_err(RequestError::protocol)?;
                let contents = if has_contents != 0 {
                    Some(reader.string().map_err(RequestError::protocol)?)
                } else {
                    None
                };
                let has_width = reader.u8().map_err(RequestError::protocol)?;
                let width = reader.f64().map_err(RequestError::protocol)? as f32;
                let bounds = if reader.remaining() == 0 {
                    None
                } else {
                    Some(TextRect {
                        left: reader.f64().map_err(RequestError::protocol)?,
                        top: reader.f64().map_err(RequestError::protocol)?,
                        right: reader.f64().map_err(RequestError::protocol)?,
                        bottom: reader.f64().map_err(RequestError::protocol)?,
                    })
                };
                reader.finish().map_err(RequestError::protocol)?;
                if has_width > 1
                    || (has_width == 1 && !(MIN_STROKE_WIDTH..=MAX_STROKE_WIDTH).contains(&width))
                {
                    return Err(RequestError::invalid("Invalid annotation width"));
                }
                let color = (has_color != 0).then_some(AnnotationColor {
                    red,
                    green,
                    blue,
                    alpha,
                });
                let width = (has_width != 0).then_some(width);
                let document = self.require_document()?;
                document
                    .update_annotation(
                        page,
                        index,
                        color,
                        contents.as_deref(),
                        width,
                        bounds,
                        &cancel,
                    )
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::RemoveAnnotation => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .remove_annotation(page, index, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::InsertText => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let x = reader.f64().map_err(RequestError::protocol)?;
                let y = reader.f64().map_err(RequestError::protocol)?;
                let size = reader.f64().map_err(RequestError::protocol)? as f32;
                let red = reader.u8().map_err(RequestError::protocol)?;
                let green = reader.u8().map_err(RequestError::protocol)?;
                let blue = reader.u8().map_err(RequestError::protocol)?;
                let alpha = reader.u8().map_err(RequestError::protocol)?;
                let text = reader.string().map_err(RequestError::protocol)?;
                let font = if reader.remaining() == 0 {
                    crate::engine::TextFont::Helvetica
                } else {
                    let id = reader.u8().map_err(RequestError::protocol)?;
                    *crate::engine::TextFont::ALL
                        .get(id as usize)
                        .ok_or_else(|| RequestError::invalid("Invalid text font"))?
                };
                reader.finish().map_err(RequestError::protocol)?;
                if text.is_empty() || text.chars().count() > 512 || !size.is_finite() {
                    return Err(RequestError::invalid("Invalid text insertion"));
                }
                let document = self.require_document()?;
                document
                    .insert_text_with_font(
                        page,
                        &text,
                        x,
                        y,
                        size,
                        font,
                        AnnotationColor {
                            red,
                            green,
                            blue,
                            alpha,
                        },
                        &cancel,
                    )
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::AddTextOverlays => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let count = reader.u8().map_err(RequestError::protocol)? as usize;
                if count == 0 || count > 32 {
                    return Err(RequestError::invalid("Invalid overlay count"));
                }
                let mut overlays = Vec::with_capacity(count);
                for _ in 0..count {
                    let text = reader.string().map_err(RequestError::protocol)?;
                    let x = reader.f64().map_err(RequestError::protocol)?;
                    let y = reader.f64().map_err(RequestError::protocol)?;
                    let size = reader.f64().map_err(RequestError::protocol)? as f32;
                    let font_id = reader.u8().map_err(RequestError::protocol)?;
                    let font = *crate::engine::TextFont::ALL
                        .get(font_id as usize)
                        .ok_or_else(|| RequestError::invalid("Invalid overlay font"))?;
                    let red = reader.u8().map_err(RequestError::protocol)?;
                    let green = reader.u8().map_err(RequestError::protocol)?;
                    let blue = reader.u8().map_err(RequestError::protocol)?;
                    let alpha = reader.u8().map_err(RequestError::protocol)?;
                    let rotation = reader.f64().map_err(RequestError::protocol)? as f32;
                    let align = crate::engine::TextAlign::from_u8(
                        reader.u8().map_err(RequestError::protocol)?,
                    )
                    .ok_or_else(|| RequestError::invalid("Invalid overlay alignment"))?;
                    let overlay = crate::engine::TextOverlay {
                        text,
                        x,
                        y,
                        size,
                        font,
                        color: AnnotationColor {
                            red,
                            green,
                            blue,
                            alpha,
                        },
                        rotation,
                        align,
                    };
                    if !overlay.validate() {
                        return Err(RequestError::invalid("Invalid overlay text"));
                    }
                    overlays.push(overlay);
                }
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .add_text_overlays(page, &overlays, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::ListFormFields => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let fields = document
                    .list_form_fields(page, &cancel)
                    .map_err(RequestError::from)?;
                if fields.len() > 2048 {
                    return Err(RequestError::backend("Too many form fields"));
                }
                let mut writer = PayloadWriter::ok();
                writer.u32(fields.len() as u32);
                for field in &fields {
                    let kind = match field.kind {
                        crate::engine::FormFieldKind::Text => 0u8,
                        crate::engine::FormFieldKind::Checkbox => 1,
                        crate::engine::FormFieldKind::Radio => 2,
                        crate::engine::FormFieldKind::Combo => 3,
                        crate::engine::FormFieldKind::List => 4,
                        crate::engine::FormFieldKind::Other => 5,
                    };
                    writer
                        .u32(field.index)
                        .u8(kind)
                        .string(&field.name)
                        .string(&field.value)
                        .u8(u8::from(field.checked))
                        .u8(u8::from(field.read_only))
                        .f64(field.rect.left)
                        .f64(field.rect.top)
                        .f64(field.rect.right)
                        .f64(field.rect.bottom)
                        .u8(field.options.len().min(255) as u8);
                    for option in field.options.iter().take(255) {
                        writer.string(option);
                    }
                    writer.u8(field.selected_options.len().min(255) as u8);
                    for option in field.selected_options.iter().take(255) {
                        writer.u32(*option);
                    }
                }
                Ok(writer)
            }
            MessageType::ToggleFormField => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let field = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .toggle_form_field(page, field, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::AddOcrTextLayer => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let count = reader.u32().map_err(RequestError::protocol)?;
                if count == 0 || count > 3_000 {
                    return Err(RequestError::protocol("Invalid OCR word count"));
                }
                let mut words = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    let text = reader.string().map_err(RequestError::protocol)?;
                    if text.chars().count() > 256 {
                        return Err(RequestError::protocol("OCR word too long"));
                    }
                    let x0 = reader.f64().map_err(RequestError::protocol)?;
                    let y0 = reader.f64().map_err(RequestError::protocol)?;
                    let x1 = reader.f64().map_err(RequestError::protocol)?;
                    let y1 = reader.f64().map_err(RequestError::protocol)?;
                    words.push(crate::engine::OcrWord {
                        text,
                        x0,
                        y0,
                        x1,
                        y1,
                    });
                }
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .add_ocr_text_layer(page, &words, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::CompressImages => {
                let max_dpi = reader.u32().map_err(RequestError::protocol)?;
                let quality = reader.u8().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let images = document
                    .compress_images(max_dpi, quality, &cancel)
                    .map_err(RequestError::from)?;
                let _ = document.bump_generation();
                let mut writer = PayloadWriter::ok();
                writer.u32(document.page_count().unwrap_or(0));
                writer.u32(images);
                Ok(writer)
            }
            MessageType::CompressObjects => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let max_dpi = reader.u32().map_err(RequestError::protocol)?;
                let quality = reader.u8().map_err(RequestError::protocol)?;
                let start = reader.u32().map_err(RequestError::protocol)?;
                let limit = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                if limit == 0 {
                    return Err(RequestError::protocol("Compression batch limit is zero"));
                }
                let document = self.require_document()?;
                let batch = document
                    .compress_objects(page, max_dpi, quality, start, limit, &cancel)
                    .map_err(RequestError::from)?;
                if batch.replaced > 0 {
                    let _ = document.bump_generation();
                }
                let mut writer = PayloadWriter::ok();
                writer
                    .u32(document.page_count().unwrap_or(0))
                    .u32(batch.next)
                    .u32(batch.total)
                    .u32(batch.replaced);
                Ok(writer)
            }
            MessageType::SelectFormOption => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let field = reader.u32().map_err(RequestError::protocol)?;
                let option = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .select_form_option(page, field, option, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::SetFormText => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let field = reader.u32().map_err(RequestError::protocol)?;
                let text = reader.string().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                if text.chars().count() > 1024 {
                    return Err(RequestError::invalid("Invalid form text"));
                }
                let document = self.require_document()?;
                document
                    .set_form_text(page, field, &text, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::PrepareImageWatermark => {
                let width = reader.u32().map_err(RequestError::protocol)?;
                let height = reader.u32().map_err(RequestError::protocol)?;
                let pixels = reader.rest();
                if crate::engine::WatermarkImage::byte_len(width, height) != Some(pixels.len()) {
                    return Err(RequestError::invalid("Invalid watermark bitmap"));
                }
                let document = self.require_document()?;
                document
                    .prepare_image_watermark(
                        &mut crate::engine::WatermarkImage {
                            width,
                            height,
                            pixels: pixels.to_vec(),
                        },
                        &cancel,
                    )
                    .map_err(RequestError::from)?;
                let mut writer = PayloadWriter::ok();
                writer.u32(document.page_count().unwrap_or(0));
                Ok(writer)
            }
            MessageType::PlaceImageWatermark | MessageType::PlaceImageWatermarkBatch => {
                let count = if kind == MessageType::PlaceImageWatermarkBatch {
                    reader.u32().map_err(RequestError::protocol)? as usize
                } else {
                    1
                };
                if !(1..=crate::engine::WATERMARK_BATCH_PAGES).contains(&count) {
                    return Err(RequestError::invalid("Invalid watermark batch size"));
                }
                let mut pages = [0; crate::engine::WATERMARK_BATCH_PAGES];
                for page in &mut pages[..count] {
                    *page = reader.u32().map_err(RequestError::protocol)?;
                }
                let placement = crate::engine::WatermarkPlacement {
                    position: reader.u8().map_err(RequestError::protocol)?,
                    margin: reader.f64().map_err(RequestError::protocol)?,
                    rotation: reader.f64().map_err(RequestError::protocol)?,
                };
                let scale = reader.f64().map_err(RequestError::protocol)?;
                let last = reader.u8().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                if last > 1 {
                    return Err(RequestError::invalid("Invalid watermark batch flag"));
                }
                let document = self.require_document()?;
                document
                    .place_image_watermark_batch(
                        &pages[..count],
                        placement,
                        scale,
                        last != 0,
                        &cancel,
                    )
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::InsertImage => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let x = reader.f64().map_err(RequestError::protocol)?;
                let y = reader.f64().map_err(RequestError::protocol)?;
                let width = reader.f64().map_err(RequestError::protocol)?;
                let height = reader.f64().map_err(RequestError::protocol)?;
                let data = reader.bytes().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                if data.is_empty() || data.len() > MAX_IMAGE_BYTES {
                    return Err(RequestError::invalid("Invalid image payload"));
                }
                let document = self.require_document()?;
                document
                    .insert_image(page, &data, x, y, width, height, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::ListPageObjects => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                let objects = document
                    .list_page_objects(page, &cancel)
                    .map_err(RequestError::from)?;
                if objects.len() > MAX_PAGE_OBJECTS {
                    return Err(RequestError::backend("Too many page objects"));
                }
                let mut writer = PayloadWriter::ok();
                write_page_objects(&mut writer, &objects);
                Ok(writer)
            }
            MessageType::MoveObject => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let generation = reader.u64().map_err(RequestError::protocol)?;
                let dx = reader.f64().map_err(RequestError::protocol)?;
                let dy = reader.f64().map_err(RequestError::protocol)?;
                let rotation = if reader.remaining() == 0 {
                    0.0
                } else {
                    reader.f64().map_err(RequestError::protocol)?
                };
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .move_object_rotated(page, index, generation, dx, dy, rotation, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::ScaleObject => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let generation = reader.u64().map_err(RequestError::protocol)?;
                let sx = reader.f64().map_err(RequestError::protocol)?;
                let sy = reader.f64().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .scale_object(page, index, generation, sx, sy, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::RemoveObject => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let generation = reader.u64().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .remove_object(page, index, generation, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::EditTextStyle | MessageType::ObjectLayers => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let generation = reader.u64().map_err(RequestError::protocol)?;
                if kind == MessageType::ObjectLayers {
                    let width = reader.i32().map_err(RequestError::protocol)?;
                    let height = reader.i32().map_err(RequestError::protocol)?;
                    reader.finish().map_err(RequestError::protocol)?;
                    let layers = self
                        .require_document()?
                        .object_layers(page, index, generation, [width, height], &cancel)
                        .map_err(RequestError::from)?;
                    let length = ObjectLayers::byte_len(layers.width, layers.height)
                        .ok_or_else(|| RequestError::invalid("Invalid object layer dimensions"))?;
                    if layers.background.len() != length || layers.foreground.len() != length {
                        return Err(RequestError::invalid("Invalid object layer buffers"));
                    }
                    let mut writer = PayloadWriter::ok();
                    writer
                        .i32(layers.width)
                        .i32(layers.height)
                        .bytes(&layers.background)
                        .bytes(&layers.foreground);
                    return Ok(writer);
                }
                let edit = match reader.u8().map_err(RequestError::protocol)? {
                    TextStyleEdit::FONT => {
                        let index = reader.u8().map_err(RequestError::protocol)?;
                        TextStyleEdit::Font(
                            *crate::engine::TextFont::ALL
                                .get(index as usize)
                                .ok_or_else(|| RequestError::invalid("Unknown text font"))?,
                        )
                    }
                    TextStyleEdit::SIZE => {
                        TextStyleEdit::Size(reader.f64().map_err(RequestError::protocol)? as f32)
                    }
                    TextStyleEdit::COLOR => TextStyleEdit::Color(AnnotationColor {
                        red: reader.u8().map_err(RequestError::protocol)?,
                        green: reader.u8().map_err(RequestError::protocol)?,
                        blue: reader.u8().map_err(RequestError::protocol)?,
                        alpha: reader.u8().map_err(RequestError::protocol)?,
                    }),
                    _ => return Err(RequestError::invalid("Unknown text style operation")),
                };
                reader.finish().map_err(RequestError::protocol)?;
                let document = self.require_document()?;
                document
                    .edit_text_style(page, index, generation, edit, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::SetObjectText => {
                let page = reader.u32().map_err(RequestError::protocol)?;
                let index = reader.u32().map_err(RequestError::protocol)?;
                let generation = reader.u64().map_err(RequestError::protocol)?;
                let text = reader.string().map_err(RequestError::protocol)?;
                reader.finish().map_err(RequestError::protocol)?;
                if text.chars().count() > MAX_OBJECT_TEXT_CHARS {
                    return Err(RequestError::invalid("Object text is too long"));
                }
                let document = self.require_document()?;
                document
                    .set_object_text(page, index, generation, &text, &cancel)
                    .map_err(RequestError::from)?;
                Ok(mutation_ok(document))
            }
            MessageType::Handshake | MessageType::Shutdown => Ok(PayloadWriter::ok()),
        }
    }

    fn require_document(&mut self) -> Result<&mut NativeDocument, RequestError> {
        self.document
            .as_mut()
            .ok_or_else(|| RequestError::invalid("No document is open"))
    }
}

fn mutation_ok(document: &NativeDocument) -> PayloadWriter {
    let _ = document.bump_generation();
    let mut writer = PayloadWriter::ok();
    writer.u32(document.page_count().unwrap_or(0));
    writer
}

fn write_page_objects(writer: &mut PayloadWriter, objects: &[PageObjectInfo]) {
    writer.u32(objects.len() as u32);
    for object in objects {
        writer
            .u32(object.page)
            .u64(object.generation)
            .u32(object.index)
            .u8(object.kind.to_u8())
            .f64(object.bounds.left)
            .f64(object.bounds.top)
            .f64(object.bounds.right)
            .f64(object.bounds.bottom);
        for value in object.matrix {
            writer.f64(f64::from(value));
        }
        match object.color {
            Some(color) => {
                writer
                    .u8(1)
                    .u8(color.red)
                    .u8(color.green)
                    .u8(color.blue)
                    .u8(color.alpha);
            }
            None => {
                writer.u8(0).u8(0).u8(0).u8(0).u8(0);
            }
        }
        match &object.text {
            Some(text) => {
                writer.u8(1).string(text);
            }
            None => {
                writer.u8(0).string("");
            }
        }
        match &object.font {
            Some(font) => {
                writer.u8(1).string(font);
            }
            None => {
                writer.u8(0).string("");
            }
        }
        match object.font_size {
            Some(size) => {
                writer.u8(1).f64(f64::from(size));
            }
            None => {
                writer.u8(0).f64(0.0);
            }
        }
        match object.pixel_size {
            Some((width, height)) => {
                writer.u8(1).u32(width).u32(height);
            }
            None => {
                writer.u8(0).u32(0).u32(0);
            }
        }
        writer
            .u8(u8::from(object.transparent))
            .u8(u8::from(object.movable))
            .u8(u8::from(object.resizable))
            .u8(u8::from(object.text_editable))
            .u8(object.style_edits);
    }
}

fn granted_file(raw: u64) -> Result<std::fs::File, PdfError> {
    use std::ffi::c_void;
    use std::os::windows::io::FromRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(handle: *mut c_void) -> u32;
    }
    let handle =
        usize::try_from(raw).map_err(|_| PdfError::InvalidDocument("Invalid grant".into()))?;
    // SAFETY: GetFileType validates the kernel handle; only disk handles from
    // the trusted parent pipe are consumed. Pipe and pseudo handles stay open.
    unsafe {
        if matches!(handle, 0 | usize::MAX) || GetFileType(handle as _) != 1 {
            return Err(PdfError::InvalidDocument("Invalid document grant".into()));
        }
        Ok(std::fs::File::from_raw_handle(handle as _))
    }
}

fn document_info(document: &NativeDocument) -> PayloadWriter {
    document_info_inner(document, false)
}

fn document_info_inner(document: &NativeDocument, read_probe: bool) -> PayloadWriter {
    let caps = document.capabilities();
    let mut writer = PayloadWriter::ok();
    writer
        .u8(u8::from(!read_probe && caps.text))
        .u8(u8::from(!read_probe && caps.copy))
        .u8(u8::from(!read_probe && document.editable()))
        .u8(u8::from(caps.page_dimensions))
        .u8(u8::from(!read_probe && document.annotate()))
        .u8(u8::from(!read_probe && caps.print))
        .u8(u8::from(!read_probe && caps.print_high_quality))
        .u32(document.page_count().unwrap_or(0));
    writer
}

struct LimitedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedBuffer {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for LimitedBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(data.len()) > self.limit {
            return Err(std::io::Error::other("Saved PDF exceeds IPC payload limit"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct RequestError {
    code: ErrorCode,
    message: String,
}

impl RequestError {
    fn protocol(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidDocument,
            message: format!("Invalid request: {}", message.into()),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidDocument,
            message: message.into(),
        }
    }

    fn backend(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Backend,
            message: message.into(),
        }
    }
}

impl From<PdfError> for RequestError {
    fn from(error: PdfError) -> Self {
        let code = match error {
            PdfError::Cancelled => ErrorCode::Cancelled,
            PdfError::Unsupported => ErrorCode::Unsupported,
            PdfError::InvalidPage => ErrorCode::InvalidPage,
            PdfError::InvalidDocument(_) => ErrorCode::InvalidDocument,
            PdfError::PasswordProtected => ErrorCode::PasswordProtected,
            PdfError::Access(_) => ErrorCode::Access,
            PdfError::Render(_) => ErrorCode::Render,
            PdfError::Backend(_) => ErrorCode::Backend,
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

fn encode_error(error: &RequestError) -> (ErrorCode, String) {
    (error.code, error.message.clone())
}
