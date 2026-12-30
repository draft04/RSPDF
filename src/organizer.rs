//! Native Win32 page organizer: grid of page thumbnails with selection,
//! drag-and-drop reordering and structural editing through the reader worker.

use crate::reader_worker::{EditState, PageInfoEntry, ResultMessage};
use crate::{
    chrome,
    design::Palette,
    reader_worker::Request,
    tabs::{DocId, Ticket},
    win::H,
};
use rspdf::engine::{Capabilities, Frame, PdfError};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc},
};

pub const GENERATION_BASE: u64 = 1 << 63;
const THUMB_LIMIT: usize = 64;
const THUMB_INFLIGHT: usize = 6;
const PREFETCH: usize = 4;

const TOOLBAR_H: i32 = 44;
const STATUS_H: i32 = 28;
const MARGIN: i32 = 16;
const CARD_W: i32 = 148;
const THUMB_W: i32 = 108;
const THUMB_H: i32 = 140;
const LABEL_H: i32 = 22;
const GAP: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Insert,
    Duplicate,
    Delete,
    RotateLeft,
    RotateRight,
    Import,
    Extract,
    Undo,
    Redo,
    SaveAs,
    Close,
}

const ACTIONS: [(Action, &str, &str); 11] = [
    (Action::Insert, "Insertar", "Insert"),
    (Action::Duplicate, "Duplicar", "Duplicate"),
    (Action::Delete, "Eliminar", "Delete"),
    (Action::RotateLeft, "Rotar izq.", "Rotate left"),
    (Action::RotateRight, "Rotar der.", "Rotate right"),
    (Action::Import, "Importar", "Import"),
    (Action::Extract, "Extraer", "Extract"),
    (Action::Undo, "Deshacer", "Undo"),
    (Action::Redo, "Rehacer", "Redo"),
    (Action::SaveAs, "Guardar como", "Save as"),
    (Action::Close, "Cerrar", "Close"),
];

enum Op {
    Insert {
        index: u32,
    },
    Duplicate {
        page: u32,
        dest: u32,
    },
    Delete {
        indices: Vec<u32>,
    },
    Rotate {
        delta: i8,
    },
    SetRotation {
        page: u32,
        quarter: u8,
    },
    Move {
        indices: Vec<u32>,
        dest: u32,
    },
    Import {
        source: PathBuf,
        dest: u32,
    },
    Extract {
        indices: Vec<u32>,
        destination: PathBuf,
        protected: Vec<PathBuf>,
    },
    Undo,
    Redo,
    Save {
        destination: PathBuf,
        protected: Vec<PathBuf>,
    },
}

pub struct Organizer {
    pub hwnd: H,
    pub document: DocId,
    pub path: PathBuf,
    pub original: PathBuf,
    pub english: bool,
    pub state: EditState,
    pub pages: Vec<PageInfoEntry>,
    pub selection: Vec<u32>,
    pub focus: u32,
    pub notice: Option<String>,
    generation: u64,
    seq: u64,
    thumbs: HashMap<u32, Arc<Frame>>,
    order: VecDeque<u32>,
    requested: HashSet<u32>,
    failed: HashSet<u32>,
    queue: VecDeque<u32>,
    busy: bool,
    current: Option<Op>,
    ops: VecDeque<Op>,
    pending_info: Option<Ticket>,
    pending_state: Option<Ticket>,
    pending_select: Vec<u32>,
    scroll: i32,
    anchor: Option<u32>,
    drag: Option<(u32, i32, i32, bool)>,
    drag_cursor: (i32, i32),
    drag_bitmap: Option<chrome::PreviewBitmap>,
    pub(crate) paint_buffer: Option<crate::win::PaintBuffer>,
    drop_target: Option<usize>,
    // Layout cached by paint for hit-testing.
    buttons: Vec<(Action, [i32; 4], bool)>,
    cells: Vec<(u32, [i32; 4])>,
    cols: i32,
    dpi: i32,
    toolbar_h: i32,
    client: [i32; 4],
    row_h: i32,
    scroll_max: i32,
    content_h: i32,
    view_h: i32,
    scroll_drag: Option<(i32, i32)>,
    focus_window: bool,
}

impl Organizer {
    pub fn busy(&self) -> bool {
        self.busy || self.current.is_some() || !self.ops.is_empty()
    }

    pub fn new(
        document: DocId,
        path: PathBuf,
        original: PathBuf,
        hwnd: H,
        english: bool,
        jobs: Option<&mpsc::Sender<Request>>,
    ) -> Self {
        let mut organizer = Self {
            hwnd,
            document,
            path,
            original,
            english,
            state: EditState::default(),
            pages: Vec::new(),
            selection: Vec::new(),
            focus: 0,
            notice: None,
            generation: 0,
            seq: 0,
            thumbs: HashMap::new(),
            order: VecDeque::new(),
            requested: HashSet::new(),
            failed: HashSet::new(),
            queue: VecDeque::new(),
            busy: false,
            current: None,
            ops: VecDeque::new(),
            pending_info: None,
            pending_state: None,
            pending_select: Vec::new(),
            scroll: 0,
            anchor: None,
            drag: None,
            drag_cursor: (0, 0),
            drag_bitmap: None,
            paint_buffer: None,
            drop_target: None,
            buttons: Vec::new(),
            cells: Vec::new(),
            cols: 1,
            dpi: 96,
            toolbar_h: TOOLBAR_H,
            client: [0; 4],
            row_h: 1,
            scroll_max: 0,
            content_h: 1,
            view_h: 1,
            scroll_drag: None,
            focus_window: false,
        };
        // Ask for the document state and the page list right away.
        organizer.state = EditState {
            capabilities: Capabilities::default(),
            ..EditState::default()
        };
        let ticket = organizer.ticket(jobs.is_none());
        organizer.pending_state = Some(ticket);
        organizer.send(
            jobs,
            Request::DocumentState {
                id: ticket,
                path: organizer.path.clone(),
                cancel: rspdf::engine::Cancellation::default(),
            },
        );
        let info = organizer.ticket(false);
        organizer.pending_info = Some(info);
        organizer.send(
            jobs,
            Request::PageInfo {
                id: info,
                path: organizer.path.clone(),
                cancel: rspdf::engine::Cancellation::default(),
            },
        );
        organizer
    }

    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn current_generation(&self) -> u64 {
        GENERATION_BASE.wrapping_add(self.generation)
    }

    fn ticket(&mut self, _dummy: bool) -> Ticket {
        self.seq = self.seq.wrapping_add(1);
        Ticket {
            document: self.document,
            generation: self.current_generation(),
            request: self.seq,
        }
    }

    fn send(&mut self, jobs: Option<&mpsc::Sender<Request>>, request: Request) {
        let Some(jobs) = jobs else {
            self.notice = Some(self.text(
                "No se pudo enviar la operación: trabajador no disponible",
                "Could not send the operation: worker unavailable",
            ));
            return;
        };
        if jobs.send(request).is_err() {
            self.notice = Some(self.text(
                "No se pudo enviar la operación: el trabajador se detuvo",
                "Could not send the operation: the worker stopped",
            ));
            self.busy = false;
            self.current = None;
        }
    }

    fn text(&self, es: &str, en: &str) -> String {
        if self.english { en.into() } else { es.into() }
    }

    pub fn dirty(&self) -> bool {
        self.state.dirty
    }

    pub fn editable(&self) -> bool {
        self.state.capabilities.edit
    }

    fn loading(&self) -> bool {
        self.busy || self.pending_info.is_some() || self.pending_state.is_some()
    }

    pub fn title(&self) -> String {
        let name = self
            .path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy();
        let mark = if self.dirty() { " •" } else { "" };
        if self.english {
            format!("Organize pages · {name}{mark} — RSPDF")
        } else {
            format!("Organizar páginas · {name}{mark} — RSPDF")
        }
    }

    pub fn enabled(&self, action: Action) -> bool {
        if action == Action::Close {
            return true;
        }
        if !self.editable() || self.loading() || !self.ops.is_empty() {
            return false;
        }
        match action {
            Action::Undo => self.state.can_undo,
            Action::Redo => self.state.can_redo,
            Action::Insert | Action::Import | Action::SaveAs => !self.pages.is_empty(),
            Action::Extract => !self.selection.is_empty(),
            Action::Duplicate => self.selection.len() == 1 && !self.pages.is_empty(),
            Action::Delete => {
                !self.selection.is_empty()
                    && self.selection.len() < self.pages.len()
                    && self.pages.len() > 1
            }
            Action::RotateLeft | Action::RotateRight => !self.selection.is_empty(),
            Action::Close => true,
        }
    }

    pub fn any_action_at(&self, x: i32, y: i32) -> Option<(Action, bool)> {
        self.buttons.iter().find_map(|(action, rect, enabled)| {
            (x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3])
                .then_some((*action, *enabled))
        })
    }

    pub fn command(&mut self, action: Action, jobs: Option<&mpsc::Sender<Request>>) {
        match action {
            Action::Close => return,
            Action::Insert => {
                if !self.enabled(action) {
                    return;
                }
                let index = self
                    .selection
                    .iter()
                    .copied()
                    .max()
                    .or(self
                        .pages
                        .len()
                        .checked_sub(1)
                        .map(|_| self.focus.min(self.pages.len().saturating_sub(1) as u32)))
                    .map_or(0, |index| index + 1);
                self.pending_select = vec![index];
                self.ops.push_back(Op::Insert { index });
            }
            Action::Duplicate => {
                if !self.enabled(action) {
                    return;
                }
                let Some(&page) = self.selection.first() else {
                    return;
                };
                let dest = page + 1;
                self.pending_select = vec![dest];
                self.ops.push_back(Op::Duplicate { page, dest });
            }
            Action::Delete => {
                if !self.enabled(action) {
                    return;
                }
                let mut indices = self.selection.clone();
                indices.sort_unstable();
                let first = indices[0];
                self.pending_select = vec![first.min(self.pages.len().saturating_sub(2) as u32)];
                self.ops.push_back(Op::Delete { indices });
            }
            Action::RotateLeft | Action::RotateRight => {
                if !self.enabled(action) {
                    return;
                }
                let delta = if action == Action::RotateLeft { -1 } else { 1 };
                self.ops.push_back(Op::Rotate { delta });
            }
            Action::Undo => {
                if self.enabled(action) {
                    self.pending_select.clear();
                    self.ops.push_back(Op::Undo);
                }
            }
            Action::Redo => {
                if self.enabled(action) {
                    self.pending_select.clear();
                    self.ops.push_back(Op::Redo);
                }
            }
            Action::Import | Action::SaveAs | Action::Extract => {}
        }
        self.dispatch_next(jobs);
    }

    pub fn select_all(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        self.selection = (0..self.pages.len() as u32).collect();
        self.anchor = Some(0);
        self.focus = 0;
    }

    pub fn deselect_all(&mut self) {
        self.selection.clear();
        self.anchor = None;
        self.drag = None;
        self.drop_target = None;
    }

    pub fn invert_selection(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        let mut next: Vec<u32> = (0..self.pages.len() as u32)
            .filter(|index| !self.selection.contains(index))
            .collect();
        next.sort_unstable();
        self.selection = next;
        self.anchor = self.selection.first().copied();
        self.drag = None;
        self.drop_target = None;
    }

    pub fn import_from(&mut self, source: PathBuf, jobs: Option<&mpsc::Sender<Request>>) {
        if !self.editable() || self.loading() {
            return;
        }
        let dest = self
            .selection
            .iter()
            .copied()
            .max()
            .map_or(self.pages.len() as u32, |index| index + 1);
        self.pending_select = vec![dest];
        self.ops.push_front(Op::Import { source, dest });
        self.dispatch_next(jobs);
    }

    pub fn save_to(
        &mut self,
        destination: PathBuf,
        protected: Vec<PathBuf>,
        jobs: Option<&mpsc::Sender<Request>>,
    ) {
        if !self.editable() || self.loading() {
            return;
        }
        self.ops.push_back(Op::Save {
            destination,
            protected,
        });
        self.dispatch_next(jobs);
    }

    pub fn extract_to(
        &mut self,
        destination: PathBuf,
        protected: Vec<PathBuf>,
        jobs: Option<&mpsc::Sender<Request>>,
    ) {
        if !self.editable() || self.loading() {
            return;
        }
        let mut indices: Vec<u32> = self
            .selection
            .iter()
            .copied()
            .filter(|index| (*index as usize) < self.pages.len())
            .collect();
        indices.sort_unstable();
        if indices.is_empty() {
            return;
        }
        self.ops.push_back(Op::Extract {
            indices,
            destination,
            protected,
        });
        self.dispatch_next(jobs);
    }

    fn dispatch_next(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        if self.busy || self.current.is_some() {
            return;
        }
        let Some(op) = self.ops.pop_front() else {
            return;
        };
        if !matches!(op, Op::Save { .. } | Op::Extract { .. }) {
            self.bump();
        }
        let ticket = self.ticket(false);
        let path = self.path.clone();
        let cancel = rspdf::engine::Cancellation::default();
        let request = match &op {
            Op::Insert { index } => Request::InsertBlankPage {
                id: ticket,
                path,
                index: *index,
                cancel,
            },
            Op::Duplicate { page, dest } => Request::DuplicatePage {
                id: ticket,
                path,
                page: *page,
                dest_index: *dest,
                cancel,
            },
            Op::Delete { indices } => Request::DeletePages {
                id: ticket,
                path,
                page_indices: indices.clone(),
                cancel,
            },
            Op::Rotate { delta } => {
                // One request per selected page, applied in sequence.
                let pages: Vec<u32> = self
                    .selection
                    .iter()
                    .copied()
                    .filter(|index| (*index as usize) < self.pages.len())
                    .collect();
                if pages.is_empty() {
                    return;
                }
                let mut remainder = Vec::new();
                for &page in pages.iter().skip(1) {
                    remainder.push(page);
                }
                let page = pages[0];
                let quarter =
                    (self.pages[page as usize].rotation as i8 + *delta).rem_euclid(4) as u8;
                // Push the remaining pages back in front for the next dispatch.
                if !remainder.is_empty() {
                    let mut next = VecDeque::new();
                    for page in remainder {
                        let q =
                            (self.pages[page as usize].rotation as i8 + *delta).rem_euclid(4) as u8;
                        next.push_back(Op::SetRotation { page, quarter: q });
                    }
                    next.extend(std::mem::take(&mut self.ops));
                    self.ops = next;
                }
                Request::SetPageRotation {
                    id: ticket,
                    path,
                    page,
                    quarter_turns: quarter,
                    cancel,
                }
            }
            Op::Move { indices, dest } => Request::MovePages {
                id: ticket,
                path,
                page_indices: indices.clone(),
                dest_page_index: *dest,
                cancel,
            },
            Op::Import { source, dest } => Request::ImportPages {
                id: ticket,
                path,
                source: source.clone(),
                page_range: None,
                page_indices: None,
                dest_index: *dest,
                cancel,
            },
            Op::Extract {
                indices,
                destination,
                protected,
            } => Request::ExtractPages {
                id: ticket,
                path,
                indices: indices.clone(),
                destination: destination.clone(),
                overwrite: true,
                protected: protected.clone(),
                cancel,
            },
            Op::Undo => Request::Undo {
                id: ticket,
                path,
                cancel,
            },
            Op::Redo => Request::Redo {
                id: ticket,
                path,
                cancel,
            },
            Op::Save {
                destination,
                protected,
            } => Request::SaveAsCopy {
                id: ticket,
                path,
                destination: destination.clone(),
                overwrite: true,
                protected: protected.clone(),
                cancel,
            },
            Op::SetRotation { page, quarter } => Request::SetPageRotation {
                id: ticket,
                path,
                page: *page,
                quarter_turns: *quarter,
                cancel,
            },
        };
        self.busy = true;
        self.current = Some(op);
        self.notice = None;
        if !matches!(self.current, Some(Op::Extract { .. })) {
            self.thumbs.clear();
            self.order.clear();
            self.queue.clear();
        }
        self.drop_target = None;
        self.send(jobs, request);
    }

    fn request_info(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        let ticket = self.ticket(false);
        self.pending_info = Some(ticket);
        self.send(
            jobs,
            Request::PageInfo {
                id: ticket,
                path: self.path.clone(),
                cancel: rspdf::engine::Cancellation::default(),
            },
        );
    }

    fn request_state(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        let ticket = self.ticket(false);
        self.pending_state = Some(ticket);
        self.send(
            jobs,
            Request::DocumentState {
                id: ticket,
                path: self.path.clone(),
                cancel: rspdf::engine::Cancellation::default(),
            },
        );
    }

    /// Handles a worker message routed to the organizer.
    pub fn receive(&mut self, message: ResultMessage, jobs: Option<&mpsc::Sender<Request>>) {
        let current_gen = self.current_generation();
        match message {
            ResultMessage::Thumbnail(id, page, frame) => {
                if id.generation != current_gen {
                    return;
                }
                self.requested.remove(&page);
                self.failed.remove(&page);
                if !self.thumbs.contains_key(&page) {
                    self.order.push_back(page);
                    self.thumbs.insert(page, Arc::new(frame));
                    while self.order.len() > THUMB_LIMIT {
                        if let Some(old) = self.order.pop_front() {
                            self.thumbs.remove(&old);
                        }
                    }
                }
                self.pump(jobs);
            }
            ResultMessage::ThumbnailFailed { id, page, error } => {
                if id.generation != current_gen {
                    return;
                }
                self.requested.remove(&page);
                self.failed.insert(page);
                if self.notice.is_none() {
                    self.notice = Some(self.error(&error));
                }
                self.pump(jobs);
            }
            ResultMessage::Edited { id, result, state } => {
                if id.generation != current_gen && id.document == self.document {
                    return;
                }
                if let Some(info) = self.pending_state
                    && info == id
                {
                    self.pending_state = None;
                    self.state = state;
                    if let Err(error) = result {
                        self.notice = Some(self.error(&error));
                        self.pending_info = None;
                    } else {
                        self.request_info(jobs);
                    }
                    return;
                }
                let Some(op) = self.current.take() else {
                    // Unsolicited state update (for example from a save).
                    self.state = state;
                    if let Err(error) = result {
                        self.notice = Some(self.error(&error));
                    }
                    return;
                };
                self.busy = false;
                match result {
                    Ok(()) => {
                        self.state = state;
                        if let Op::Save { destination, .. } = &op {
                            let name = destination
                                .file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            self.notice = Some(if self.english {
                                format!("Saved copy: {name}")
                            } else {
                                format!("Copia guardada: {name}")
                            });
                        }
                        if let Op::Extract { destination, .. } = &op {
                            let name = destination
                                .file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            self.notice = Some(if self.english {
                                format!("Extracted pages: {name}")
                            } else {
                                format!("Páginas extraídas: {name}")
                            });
                        }
                        match &op {
                            Op::Insert { index } => {
                                self.selection = vec![*index];
                                self.focus = *index;
                                self.anchor = Some(*index);
                            }
                            Op::Duplicate { dest, .. } => {
                                self.selection = vec![*dest];
                                self.focus = *dest;
                                self.anchor = Some(*dest);
                            }
                            Op::Delete { indices } => {
                                self.selection.clear();
                                self.focus =
                                    indices[0].min(self.pages.len().saturating_sub(2) as u32);
                                self.anchor = Some(self.focus);
                            }
                            Op::Move { indices, dest } => {
                                self.selection = (*dest..*dest + indices.len() as u32).collect();
                                self.focus = *dest;
                                self.anchor = Some(*dest);
                            }
                            Op::Import { dest, .. } => {
                                self.selection.clear();
                                self.focus = *dest;
                                self.anchor = Some(*dest);
                            }
                            Op::Undo | Op::Redo => {
                                self.selection.clear();
                                self.focus = 0;
                                self.anchor = Some(0);
                            }
                            Op::Rotate { .. }
                            | Op::SetRotation { .. }
                            | Op::Save { .. }
                            | Op::Extract { .. } => {}
                        }
                        if self.ops.is_empty() {
                            if !matches!(op, Op::Extract { .. }) {
                                self.request_info(jobs);
                            }
                        } else {
                            self.dispatch_next(jobs);
                        }
                    }
                    Err(error) => {
                        self.ops.clear();
                        self.current = None;
                        self.notice = Some(self.error(&error));
                        self.request_state(jobs);
                    }
                }
            }
            ResultMessage::PageInfo { id, result } => {
                if id.generation != current_gen {
                    return;
                }
                if self.pending_info != Some(id) {
                    return;
                }
                self.pending_info = None;
                match result {
                    Ok(pages) => {
                        self.pages = pages;
                        self.state.page_count = self.pages.len() as u32;
                        let count = self.pages.len();
                        if count == 0 {
                            self.selection.clear();
                            self.focus = 0;
                        } else {
                            if let Some(max) = self.selection.iter().copied().max()
                                && max as usize >= count
                            {
                                self.selection.clear();
                            }
                            if self.focus as usize >= count {
                                self.focus = count.saturating_sub(1) as u32;
                            }
                            // Apply pending selection (insert, duplicate, import).
                            if !self.pending_select.is_empty() {
                                self.selection = self
                                    .pending_select
                                    .iter()
                                    .copied()
                                    .filter(|index| (*index as usize) < count)
                                    .collect();
                                if let Some(&first) = self.selection.first() {
                                    self.focus = first;
                                    self.anchor = Some(first);
                                }
                                self.pending_select.clear();
                            }
                        }
                        self.thumbs.clear();
                        self.order.clear();
                        self.requested.clear();
                        self.failed.clear();
                        self.queue.clear();
                    }
                    Err(error) => {
                        self.notice = Some(self.error(&error));
                    }
                }
            }
            _ => {}
        }
    }

    fn error(&self, error: &PdfError) -> String {
        let detail = error.to_string();
        if detail.contains("did not answer in time") {
            return self.text(
                "La operación falló: el motor auxiliar no respondió a tiempo. Se cerró el proceso; el documento conserva el último estado válido.",
                "The operation failed: the auxiliary engine did not answer in time. The process was stopped; the last valid document state is kept.",
            );
        }
        let detail = crate::visible_error(detail, self.english);
        if self.english {
            format!("The page operation failed: {detail}. The last valid document state is kept.")
        } else {
            format!(
                "La operación de páginas falló: {detail}. El documento conserva el último estado válido."
            )
        }
    }

    /// Sends queued thumbnail requests, limited to a few in flight.
    fn pump(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        let Some(jobs) = jobs else { return };
        while self.requested.len() < THUMB_INFLIGHT {
            let Some(page) = self.queue.pop_front() else {
                break;
            };
            if self.thumbs.contains_key(&page)
                || self.requested.contains(&page)
                || self.failed.contains(&page)
            {
                continue;
            }
            let ticket = self.ticket(false);
            self.requested.insert(page);
            let request = Request::Thumbnail {
                id: ticket,
                path: self.path.clone(),
                page,
                source: None,
                cancel: rspdf::engine::Cancellation::default(),
            };
            if jobs.send(request).is_err() {
                self.requested.remove(&page);
                self.notice = Some(self.text(
                    "El trabajador no está disponible",
                    "The worker is not available",
                ));
                break;
            }
        }
    }

    /// Wraps toolbar buttons into as many rows as needed so every action stays reachable.
    fn toolbar_layout(english: bool, dpi: i32, width: i32) -> (Vec<(Action, [i32; 4])>, i32) {
        let margin = Self::px(dpi, MARGIN);
        let gap = Self::px(dpi, 6);
        let bh = Self::px(dpi, 28);
        let by = Self::px(dpi, 8);
        let row_gap = Self::px(dpi, 6);
        let right = Self::px(dpi, 8);
        let max_w = (width - margin - right).max(Self::px(dpi, 24));
        let mut x = margin;
        let mut row = 0;
        let mut buttons = Vec::with_capacity(ACTIONS.len());
        for (action, es, en) in ACTIONS {
            let label = if english { en } else { es };
            let bw =
                (Self::px(dpi, 22) + (label.chars().count() as i32) * Self::px(dpi, 7)).min(max_w);
            if x > margin && x + bw > width - right {
                row += 1;
                x = margin;
            }
            let y = by + row * (bh + row_gap);
            buttons.push((action, [x, y, x + bw, y + bh]));
            x += bw + gap;
        }
        let height = by + (row + 1) * bh + row * row_gap + Self::px(dpi, 8);
        (buttons, height.max(Self::px(dpi, TOOLBAR_H)))
    }

    fn px(dpi: i32, dip: i32) -> i32 {
        (dip * dpi + 48) / 96
    }

    fn scroll(&mut self, delta: i32, jobs: Option<&mpsc::Sender<Request>>) {
        self.scroll = (self.scroll + delta).clamp(0, self.scroll_max.max(0));
        self.queue.clear();
        self.book_visible();
        self.pump(jobs);
    }

    fn begin_drag(&mut self, x: i32, y: i32, ctrl: bool, shift: bool) {
        let dpi = self.dpi;
        let margin = Self::px(dpi, MARGIN);
        let toolbar = self.toolbar_h;
        let status = Self::px(dpi, STATUS_H);
        let content_top = toolbar;
        let content_bottom = self.client[3] - status;
        if y < content_top || y >= content_bottom {
            self.drag = None;
            return;
        }
        let Some((index, rect)) = self
            .cells
            .iter()
            .find(|(_, rect)| x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3])
        else {
            if !ctrl && !shift {
                self.selection.clear();
                self.anchor = None;
                self.drag = None;
            }
            return;
        };
        let index = *index;
        let _ = (margin, rect);
        if shift {
            let anchor = self.anchor.unwrap_or(self.focus);
            let (lo, hi) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            self.selection = (lo..=hi).collect();
            self.focus = index;
        } else if ctrl {
            if let Some(position) = self.selection.iter().position(|&i| i == index) {
                self.selection.remove(position);
            } else {
                self.selection.push(index);
                self.selection.sort_unstable();
            }
            self.focus = index;
            self.anchor = Some(index);
        } else if self.selection.contains(&index) {
            self.focus = index;
            self.anchor = Some(index);
        } else {
            self.selection = vec![index];
            self.focus = index;
            self.anchor = Some(index);
        }
        if self.editable() && self.selection.contains(&index) {
            self.drag = Some((index, x, y, false));
        } else {
            self.drag = None;
        }
    }

    fn drag_move(&mut self, x: i32, y: i32) {
        let Some((index, start_x, start_y, active)) = self.drag else {
            return;
        };
        let threshold = Self::px(self.dpi, 4);
        let active = active || (x - start_x).abs() > threshold || (y - start_y).abs() > threshold;
        if !active {
            return;
        }
        self.drag_cursor = (x, y);
        self.drag = Some((index, start_x, start_y, true));
        let Some(target) = self.drop_index(x, y) else {
            self.drop_target = None;
            return;
        };
        self.drop_target = Some(target);
    }

    fn drop_index(&self, x: i32, y: i32) -> Option<usize> {
        let (first_index, first) = *self.cells.first()?;
        let cols = self.cols.max(1);
        let row_h = self.row_h.max(1);
        let first_row = first_index as i32 / cols;
        let rel_y = (y - first[1]).max(0) / row_h;
        let row = first_row + rel_y;
        let cell_w = Self::px(self.dpi, CARD_W) + Self::px(self.dpi, GAP);
        let col = ((x - first[0]).max(0) / cell_w).min(cols - 1);
        let cell_left = first[0] + col * cell_w;
        let index = row * cols + col;
        let before = x < cell_left + Self::px(self.dpi, CARD_W) / 2;
        let slot = index + i32::from(!before);
        Some(slot.clamp(0, self.pages.len() as i32) as usize)
    }

    fn finish_drag(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        let Some((_, _, _, active)) = self.drag.take() else {
            return;
        };
        self.drag_bitmap = None;
        let target = self.drop_target.take();
        if !active {
            return;
        }
        let Some(target) = target else { return };
        if !self.editable() || self.loading() || self.selection.is_empty() {
            return;
        }
        let selected: HashSet<u32> = self.selection.iter().copied().collect();
        let mut indices: Vec<u32> = self
            .selection
            .iter()
            .copied()
            .filter(|i| (*i as usize) < self.pages.len())
            .collect();
        indices.sort_unstable();
        if indices.is_empty() {
            return;
        }
        // Insertion index in the list after the moved pages are removed.
        let dest = insertion_dest(target, &selected);
        let mut rest: Vec<u32> = (0..self.pages.len() as u32)
            .filter(|i| !selected.contains(i))
            .collect();
        let tail = rest.split_off(dest as usize);
        let mut result = rest;
        result.extend(indices.iter().copied());
        result.extend(tail);
        if result == (0..self.pages.len() as u32).collect::<Vec<_>>() {
            return;
        }
        self.ops.push_back(Op::Move { indices, dest });
        self.dispatch_next(jobs);
    }

    fn book_visible(&mut self) {
        if self.pages.is_empty() || self.cells.is_empty() {
            return;
        }
        let visible_first = self.cells.first().map(|c| c.0).unwrap_or(0) as usize;
        let visible_last = self.cells.last().map(|c| c.0).unwrap_or(0) as usize;
        let lo = visible_first.saturating_sub(PREFETCH);
        let hi = (visible_last + PREFETCH + 1).min(self.pages.len());
        for page in lo..hi {
            let page = page as u32;
            if self.thumbs.contains_key(&page)
                || self.requested.contains(&page)
                || self.failed.contains(&page)
                || self.queue.contains(&page)
                || self.loading()
                || !self.editable()
            {
                continue;
            }
            self.queue.push_back(page);
        }
    }

    pub fn paint(
        &mut self,
        dc: H,
        r: [i32; 4],
        dpi: i32,
        colors: Palette,
        jobs: Option<&mpsc::Sender<Request>>,
        focused: bool,
    ) -> bool {
        self.client = r;
        self.dpi = dpi;
        self.focus_window = focused;
        let px = |dip| Self::px(dpi, dip);
        let w = r[2];
        let h = r[3];
        if !self.editable() && self.notice.is_none() && self.pending_state.is_none() {
            self.notice = Some(self.text(
                "El documento está abierto en modo de solo lectura.",
                "The document is open in read-only mode.",
            ));
        }
        let (toolbar, toolbar_h) = Self::toolbar_layout(self.english, dpi, w);
        self.toolbar_h = toolbar_h;
        chrome::fill(dc, [0, 0, w, h], colors.canvas);
        let status_h = px(STATUS_H);
        chrome::fill(dc, [0, 0, w, toolbar_h], colors.panel);
        chrome::fill(dc, [0, toolbar_h - 1, w, toolbar_h], colors.border);
        chrome::fill(dc, [0, h - status_h, w, h], colors.panel);
        chrome::fill(dc, [0, h - status_h, w, h - status_h + 1], colors.border);

        // Toolbar buttons, wrapped to extra rows when the window is narrow.
        self.buttons.clear();
        for (action, rect) in toolbar {
            let label = ACTIONS
                .iter()
                .find(|(candidate, _, _)| *candidate == action)
                .map_or("", |(_, es, en)| if self.english { *en } else { *es });
            let enabled = self.enabled(action);
            let (bg, fg, border) = if action == Action::SaveAs && enabled {
                (colors.accent, colors.accent_text, colors.accent)
            } else if enabled {
                (colors.surface, colors.text, colors.border)
            } else {
                (colors.panel, colors.secondary_text, colors.border)
            };
            chrome::rounded(dc, rect, border, px(8));
            chrome::rounded(
                dc,
                [rect[0] + 1, rect[1] + 1, rect[2] - 1, rect[3] - 1],
                bg,
                px(8),
            );
            chrome::label(
                dc,
                [rect[0] + px(2), rect[1], rect[2] - px(2), rect[3]],
                label,
                fg,
                0x25,
            );
            self.buttons.push((action, rect, enabled));
        }

        // Bottom status bar.
        let status_y = h - status_h;
        let dirty_label = if self.dirty() {
            self.text("• Cambios sin guardar", "• Unsaved changes")
        } else {
            self.text("Sin cambios pendientes", "No unsaved changes")
        };
        let dirty_color = if self.dirty() {
            colors.accent
        } else {
            colors.secondary_text
        };
        chrome::label(
            dc,
            [px(MARGIN), status_y, w / 2, h],
            &dirty_label,
            dirty_color,
            0x24,
        );
        let count_label = if self.loading() {
            self.text("Actualizando…", "Updating…")
        } else if self.selection.is_empty() {
            format!("{} {}", self.pages.len(), self.text("páginas", "pages"))
        } else {
            if self.english {
                format!(
                    "{} / {} selected  ·  Drag to reorder  ·  Ctrl+click adds  ·  Shift+click ranges",
                    self.selection.len(),
                    self.pages.len()
                )
            } else {
                format!(
                    "{} / {} seleccionadas  ·  Arrastra para reordenar  ·  Ctrl+clic añade  ·  Mayús+clic rangos",
                    self.selection.len(),
                    self.pages.len()
                )
            }
        };
        chrome::label(
            dc,
            [w / 2, status_y, w - px(MARGIN), h],
            &count_label,
            colors.secondary_text,
            0x26,
        );

        // Content area.
        let content = [0, toolbar_h, w, status_y];
        if let Some(notice) = &self.notice {
            let h_band = px(28);
            let band = [
                px(MARGIN),
                toolbar_h + px(8),
                w - px(MARGIN),
                toolbar_h + px(8) + h_band,
            ];
            chrome::fill(dc, band, colors.selection);
            frame(dc, band, colors.accent);
            let mut text = notice.as_str();
            if text.chars().count() > 140 {
                text = &text[..text
                    .char_indices()
                    .nth(140)
                    .map_or(text.len(), |(index, _)| index)];
            }
            chrome::label(
                dc,
                [band[0] + px(8), band[1], band[2] - px(8), band[3]],
                text,
                colors.text,
                0x24,
            );
        }
        let top_offset = if self.notice.is_some() { px(44) } else { 0 };
        let view_top = content[1] + top_offset + px(MARGIN);
        let view_bottom = content[3] - px(MARGIN);
        let margin = px(MARGIN);
        let card_w = px(CARD_W);
        let thumb_w = px(THUMB_W);
        let thumb_h = px(THUMB_H);
        let label_h = px(LABEL_H);
        let gap = px(GAP);
        let available = (w - 2 * margin + gap).max(1);
        let cols = (available / (card_w + gap)).max(1);
        let row_h = thumb_h + label_h + gap;
        self.cols = cols;
        self.row_h = row_h;
        let count = self.pages.len() as i32;
        let rows = (count + cols - 1) / cols;
        let content_h = rows * row_h + 2 * margin;
        let view_h = (view_bottom - view_top).max(1);
        self.content_h = content_h;
        self.view_h = view_h;
        self.scroll_max = (content_h - view_h).max(0);
        self.scroll = self.scroll.clamp(0, self.scroll_max);
        self.cells.clear();

        if self.loading() && self.pages.is_empty() {
            chrome::label(
                dc,
                content,
                &self.text("Cargando páginas…", "Loading pages…"),
                colors.secondary_text,
                0x25,
            );
            return true;
        }
        if self.pages.is_empty() {
            chrome::label(
                dc,
                content,
                &if !self.editable() {
                    self.text(
                        "El documento está abierto en modo de solo lectura.",
                        "The document is open in read-only mode.",
                    )
                } else {
                    self.text(
                        "Este documento no tiene páginas legibles.",
                        "This document has no readable pages.",
                    )
                },
                colors.secondary_text,
                0x25,
            );
            return true;
        }

        let start_y = view_top - self.scroll + margin;
        let saved = unsafe { crate::win::SaveDC(dc) };
        if saved != 0 {
            unsafe {
                crate::win::IntersectClipRect(dc, 0, content[1] + 1, w, content[3] - 1);
            }
        }
        let first_row = ((view_top - start_y) / row_h).max(0);
        let last_row = ((view_bottom - start_y) / row_h + 1).min(rows);
        for row in first_row..last_row {
            for col in 0..cols {
                let index = row * cols + col;
                if index >= count {
                    break;
                }
                let index = index as u32;
                let cx = margin + col * (card_w + gap);
                let cy = start_y + row * row_h;
                let rect = [cx, cy, cx + card_w, cy + thumb_h + label_h];
                if rect[3] < content[1] || rect[1] > content[3] {
                    continue;
                }
                self.cells.push((index, rect));
                let selected = self.selection.contains(&index);
                if selected {
                    chrome::fill(dc, rect, colors.selection);
                    frame(dc, rect, colors.accent);
                    frame(
                        dc,
                        [rect[0] + 1, rect[1] + 1, rect[2] - 1, rect[3] - 1],
                        colors.accent,
                    );
                } else {
                    chrome::fill(dc, rect, colors.panel);
                    frame(dc, rect, colors.border);
                }
                let thumb_area = [
                    rect[0] + (card_w - thumb_w) / 2,
                    rect[1] + px(4),
                    rect[0] + (card_w + thumb_w) / 2,
                    rect[1] + thumb_h - px(4),
                ];
                chrome::fill(dc, thumb_area, colors.canvas);
                let info = self.pages[index as usize];
                let rotated = info.rotation % 2 == 1;
                let (pw, ph) = if rotated {
                    (info.height_points.max(1.0), info.width_points.max(1.0))
                } else {
                    (info.width_points.max(1.0), info.height_points.max(1.0))
                };
                let box_w = thumb_area[2] - thumb_area[0];
                let box_h = thumb_area[3] - thumb_area[1];
                let scale = (box_w as f64 / pw).min(box_h as f64 / ph);
                let dw = ((pw * scale).round() as i32).clamp(1, box_w);
                let dh = ((ph * scale).round() as i32).clamp(1, box_h);
                let dx = thumb_area[0] + (box_w - dw) / 2;
                let dy = thumb_area[1] + (box_h - dh) / 2;
                if let Some(frame) = self.thumbs.get(&index) {
                    chrome::fill(
                        dc,
                        [dx - 1, dy - 1, dx + dw + 1, dy + dh + 1],
                        colors.border,
                    );
                    if !chrome::bitmap(dc, frame, dx, dy, dw, dh) {
                        chrome::label(
                            dc,
                            thumb_area,
                            &self.text("Error", "Error"),
                            colors.secondary_text,
                            0x25,
                        );
                    }
                } else if self.failed.contains(&index) || !self.editable() {
                    chrome::label(
                        dc,
                        thumb_area,
                        &self.text("No disponible", "Unavailable"),
                        colors.secondary_text,
                        0x25,
                    );
                } else {
                    chrome::label(
                        dc,
                        thumb_area,
                        &self.text("Cargando…", "Loading…"),
                        colors.secondary_text,
                        0x25,
                    );
                }
                let label_rect = [
                    rect[0] + px(4),
                    rect[1] + thumb_h,
                    rect[2] - px(4),
                    rect[3] - px(2),
                ];
                let label = if self.english {
                    format!("Page {}", index + 1)
                } else {
                    format!("Página {}", index + 1)
                };
                chrome::label(dc, label_rect, &label, colors.text, 0x24);
                if selected && self.drag.is_some_and(|drag| drag.3) {
                    chrome::alpha_fill(dc, rect, colors.panel, 105);
                }
                if self.focus == index && focused {
                    unsafe {
                        crate::win::DrawFocusRect(dc, &rect);
                    }
                }
            }
        }
        if let Some((index, _, _, true)) = self.drag {
            if self.drag_bitmap.is_none() {
                self.drag_bitmap = self.thumbs.get(&index).and_then(|frame| {
                    chrome::PreviewBitmap::from_frame(
                        frame,
                        rspdf::text::TextRect {
                            left: 0.0,
                            top: 0.0,
                            right: 1.0,
                            bottom: 1.0,
                        },
                    )
                });
            }
            let rect = self.ghost_rect();
            chrome::alpha_fill(
                dc,
                [rect[0] + 3, rect[1] + 4, rect[2] + 3, rect[3] + 4],
                0,
                48,
            );
            if let Some(bitmap) = &self.drag_bitmap {
                bitmap.paint(dc, rect, 215, false);
            }
        }
        // Drop target indicator.
        if let Some(bar) = self.drop_region() {
            chrome::fill(dc, bar, colors.accent);
        }
        // Scrollbar indicator.
        if self.scroll_max > 0 {
            let track = [w - px(10), view_top, w - px(6), view_bottom];
            chrome::fill(dc, track, colors.surface);
            let thumb_h_px = ((view_h as f32 / content_h as f32) * (track[3] - track[1]) as f32)
                .max(px(24) as f32) as i32;
            let travel = (track[3] - track[1] - thumb_h_px).max(0);
            let pos = if self.scroll_max > 0 {
                (self.scroll as f32 / self.scroll_max as f32 * travel as f32) as i32
            } else {
                0
            };
            chrome::fill(
                dc,
                [
                    track[0],
                    track[1] + pos,
                    track[2],
                    track[1] + pos + thumb_h_px,
                ],
                colors.border,
            );
        }
        if saved != 0 {
            unsafe {
                crate::win::RestoreDC(dc, saved);
            }
        }
        if !self.drag.is_some_and(|drag| drag.3) {
            self.book_visible();
            self.pump(jobs);
        }
        true
    }

    pub fn mouse_down(&mut self, x: i32, y: i32, ctrl: bool, shift: bool) {
        let dpi = self.dpi;
        let toolbar_h = self.toolbar_h;
        let status = Self::px(dpi, STATUS_H);
        let view_bottom = self.client[3] - status;
        if y >= toolbar_h
            && y < view_bottom
            && self.scroll_max > 0
            && x >= self.client[2] - Self::px(dpi, 16)
        {
            self.scroll_drag = Some((y, self.scroll));
            self.drag = None;
            return;
        }
        if y < toolbar_h {
            self.drag = None;
            return;
        }
        self.begin_drag(x, y, ctrl, shift);
    }

    fn ghost_rect(&self) -> [i32; 4] {
        let (x, y) = self.drag_cursor;
        let width = Self::px(self.dpi, 84);
        let height = Self::px(self.dpi, 104);
        let (width, height) = self
            .drag_bitmap
            .as_ref()
            .map_or((width, height), |bitmap| bitmap.fit(width, height));
        let gap = Self::px(self.dpi, 10);
        let [left, top, right, bottom] = self.grid_region();
        let x = if x + gap + width <= right {
            x + gap
        } else {
            x - gap - width
        };
        let y = if y + gap + height <= bottom {
            y + gap
        } else {
            y - gap - height
        };
        let x = x.clamp(left, (right - width).max(left));
        let y = y.clamp(top, (bottom - height).max(top));
        [x, y, x + width, y + height]
    }

    pub fn drag_region(&self) -> Option<[i32; 4]> {
        self.drag.filter(|drag| drag.3)?;
        let [l, t, r, b] = self.ghost_rect();
        Some([l, t, r + 3, b + 4])
    }

    pub fn grid_region(&self) -> [i32; 4] {
        [
            0,
            self.toolbar_h,
            self.client[2],
            self.client[3] - Self::px(self.dpi, STATUS_H),
        ]
    }

    pub fn drop_region(&self) -> Option<[i32; 4]> {
        let target = self.drop_target? as i32;
        let (index, first) = *self.cells.first()?;
        let cols = self.cols.max(1);
        let gap = Self::px(self.dpi, GAP);
        let x = first[0] + (target % cols) * (Self::px(self.dpi, CARD_W) + gap) - gap / 2;
        let y = first[1] + (target / cols - index as i32 / cols) * self.row_h;
        let line = Self::px(self.dpi, 2);
        Some([x - line, y, x + line, y + first[3] - first[1]])
    }

    pub fn cancel_drag(&mut self) -> bool {
        let active = self.drag.take().is_some() || self.scroll_drag.is_some();
        self.scroll_drag = None;
        self.drag_bitmap = None;
        self.drop_target = None;
        active
    }

    pub fn autoscroll_drag(&mut self) -> bool {
        if self.drag_region().is_none() {
            return false;
        }
        let (x, y) = self.drag_cursor;
        let [_, top, _, bottom] = self.grid_region();
        let edge = Self::px(self.dpi, 32);
        let step = Self::px(self.dpi, 16);
        let delta = if y < top + edge {
            -step
        } else if y > bottom - edge {
            step
        } else {
            0
        };
        let next = (self.scroll + delta).clamp(0, self.scroll_max);
        if next == self.scroll {
            return false;
        }
        let dy = self.scroll - next;
        self.scroll = next;
        for (_, rect) in &mut self.cells {
            rect[1] += dy;
            rect[3] += dy;
        }
        self.drop_target = self.drop_index(x, y.clamp(top, bottom.max(top)));
        true
    }

    pub fn scrolling_with_mouse(&self) -> bool {
        self.scroll_drag.is_some()
    }

    pub fn mouse_move(&mut self, x: i32, y: i32) {
        if let Some((start_y, start_scroll)) = self.scroll_drag {
            let dpi = self.dpi;
            let toolbar_h = self.toolbar_h;
            let status = Self::px(dpi, STATUS_H);
            let view_h = (self.client[3] - status - toolbar_h).max(1);
            let view_top = toolbar_h + Self::px(dpi, MARGIN);
            let track_h = (self.client[3] - status - Self::px(dpi, MARGIN) - view_top).max(1);
            let thumb = ((view_h as f32 / self.content_h.max(1) as f32) * track_h as f32)
                .max(Self::px(dpi, 24) as f32) as i32;
            let travel = (track_h - thumb).max(1);
            let delta = y - start_y;
            let next =
                start_scroll + (delta as i64 * self.scroll_max as i64 / travel as i64) as i32;
            self.scroll = next.clamp(0, self.scroll_max);
            return;
        }
        self.drag_move(x, y);
    }

    pub fn mouse_up(&mut self, jobs: Option<&mpsc::Sender<Request>>) {
        if self.scroll_drag.take().is_some() {
            return;
        }
        self.finish_drag(jobs);
    }

    pub fn wheel(&mut self, delta: i32, jobs: Option<&mpsc::Sender<Request>>) {
        let lines = if delta > 0 { -3 } else { 3 };
        let step = lines * Self::px(self.dpi, 40);
        self.scroll(step, jobs);
    }

    /// Handles keys. Returns an action that needs a dialog from the main loop.
    pub fn key(
        &mut self,
        vk: usize,
        ctrl: bool,
        shift: bool,
        alt: bool,
        jobs: Option<&mpsc::Sender<Request>>,
    ) -> Option<Action> {
        if vk == 27 && !self.editable() {
            return Some(Action::Close);
        }
        if !self.editable() && !matches!(vk, 27 | 37 | 38 | 39 | 40 | 36 | 35 | 9) {
            return None;
        }
        if self.loading() && !matches!(vk, 27 | 37 | 38 | 39 | 40) {
            return None;
        }
        let cols = self.cols.max(1);
        let count = self.pages.len() as i32;
        if count == 0 {
            if vk == 27 {
                return Some(Action::Close);
            }
            return None;
        }
        match vk {
            27 => {
                if !self.selection.is_empty() || self.drag.is_some() {
                    self.selection.clear();
                    self.drag = None;
                    self.drop_target = None;
                    self.anchor = None;
                } else {
                    return Some(Action::Close);
                }
            }
            65 if ctrl => {
                if shift {
                    self.invert_selection();
                } else {
                    self.select_all();
                }
            }
            68 if ctrl => self.deselect_all(),
            37 | 39 => {
                let delta = if vk == 37 { -1 } else { 1 };
                if alt {
                    self.move_selection(delta, jobs);
                    return None;
                }
                let focus = (self.focus as i32 + delta).clamp(0, count - 1) as u32;
                self.focus = focus;
                if shift {
                    let anchor = self.anchor.unwrap_or(focus);
                    let (lo, hi) = if anchor <= focus {
                        (anchor, focus)
                    } else {
                        (focus, anchor)
                    };
                    self.selection = (lo..=hi).collect();
                } else if !ctrl {
                    self.selection = vec![focus];
                    self.anchor = Some(focus);
                }
                self.ensure_visible(focus);
            }
            38 | 40 => {
                let delta = if vk == 38 { -cols } else { cols };
                if ctrl {
                    self.move_selection(if vk == 38 { -1 } else { 1 }, jobs);
                    return None;
                }
                let focus = (self.focus as i32 + delta).clamp(0, count - 1) as u32;
                self.focus = focus;
                if shift {
                    let anchor = self.anchor.unwrap_or(focus);
                    let (lo, hi) = if anchor <= focus {
                        (anchor, focus)
                    } else {
                        (focus, anchor)
                    };
                    self.selection = (lo..=hi).collect();
                } else {
                    self.selection = vec![focus];
                    self.anchor = Some(focus);
                }
                self.ensure_visible(focus);
            }
            36 => {
                self.focus = 0;
                self.scroll = 0;
                if !shift {
                    self.selection = vec![0];
                    self.anchor = Some(0);
                }
            }
            35 => {
                let last = (count - 1) as u32;
                self.focus = last;
                self.scroll = self.scroll_max;
                if !shift {
                    self.selection = vec![last];
                    self.anchor = Some(last);
                }
            }
            32 => {
                if let Some(position) = self.selection.iter().position(|&i| i == self.focus) {
                    self.selection.remove(position);
                } else {
                    self.selection.push(self.focus);
                    self.selection.sort_unstable();
                }
                self.anchor = Some(self.focus);
            }
            46 => {
                if self.enabled(Action::Delete) {
                    self.command(Action::Delete, jobs);
                }
            }
            45 => {
                if self.enabled(Action::Insert) {
                    self.command(Action::Insert, jobs);
                }
            }
            90 if ctrl => {
                if shift {
                    self.command(Action::Redo, jobs);
                } else {
                    self.command(Action::Undo, jobs);
                }
            }
            89 if ctrl => self.command(Action::Redo, jobs),
            68 if ctrl => {
                if self.enabled(Action::Duplicate) {
                    self.command(Action::Duplicate, jobs);
                }
            }
            83 if ctrl => return Some(Action::SaveAs),
            73 if ctrl => return Some(Action::Import),
            _ => {}
        }
        None
    }

    fn move_selection(&mut self, delta: i32, jobs: Option<&mpsc::Sender<Request>>) {
        if !self.editable() || self.loading() || self.selection.is_empty() {
            return;
        }
        let mut selected: Vec<u32> = self
            .selection
            .iter()
            .copied()
            .filter(|i| (*i as usize) < self.pages.len())
            .collect();
        selected.sort_unstable();
        if selected.is_empty() {
            return;
        }
        let count = self.pages.len() as i32;
        let target: i32 = if delta < 0 {
            selected[0] as i32 + delta.max(-1)
        } else {
            selected[selected.len() - 1] as i32 + delta.min(1)
        };
        // Insertion slot in the full list, clamped to 0..=count.
        let slot = if delta < 0 {
            target.clamp(0, count) as u32
        } else {
            (target + 1).clamp(0, count) as u32
        };
        let selected_set: HashSet<u32> = selected.iter().copied().collect();
        let dest = (0..slot).filter(|i| !selected_set.contains(i)).count() as u32;
        let mut rest: Vec<u32> = (0..self.pages.len() as u32)
            .filter(|i| !selected_set.contains(i))
            .collect();
        let tail = rest.split_off(dest as usize);
        let mut result = rest;
        result.extend(selected.iter().copied());
        result.extend(tail);
        if result == (0..self.pages.len() as u32).collect::<Vec<_>>() {
            return;
        }
        self.ops.push_back(Op::Move {
            indices: selected,
            dest,
        });
        self.dispatch_next(jobs);
    }

    fn ensure_visible(&mut self, page: u32) {
        if self.cells.is_empty() {
            return;
        }
        let row_h = self.row_h.max(1);
        let row = page as i32 / self.cols.max(1);
        let start_y = self.toolbar_h + Self::px(self.dpi, MARGIN);
        let target_top = row * row_h;
        let target_bottom = target_top + row_h;
        let view_h = (self.client[3] - Self::px(self.dpi, STATUS_H) - start_y).max(1);
        if target_top < self.scroll {
            self.scroll = target_top.max(0);
        } else if target_bottom > self.scroll + view_h {
            self.scroll = (target_bottom - view_h).max(0);
        }
        self.scroll = self.scroll.clamp(0, self.scroll_max.max(0));
    }
}

fn frame(dc: H, rect: [i32; 4], color: u32) {
    chrome::fill(dc, [rect[0], rect[1], rect[2], rect[1] + 1], color);
    chrome::fill(dc, [rect[0], rect[3] - 1, rect[2], rect[3]], color);
    chrome::fill(dc, [rect[0], rect[1], rect[0] + 1, rect[3]], color);
    chrome::fill(dc, [rect[2] - 1, rect[1], rect[2], rect[3]], color);
}

fn insertion_dest(target: usize, selected: &HashSet<u32>) -> u32 {
    (0..target)
        .filter(|index| !selected.contains(&(*index as u32)))
        .count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_helpers_invert_and_deselect() {
        let mut org = Organizer::new(
            1,
            PathBuf::from("a.pdf"),
            PathBuf::from("a.pdf"),
            1,
            false,
            None,
        );
        org.pages = vec![
            PageInfoEntry {
                width_points: 100.0,
                height_points: 100.0,
                rotation: 0,
            };
            5
        ];
        org.select_all();
        assert_eq!(org.selection, vec![0, 1, 2, 3, 4]);
        org.deselect_all();
        assert!(org.selection.is_empty());
        org.selection = vec![1, 3];
        org.invert_selection();
        assert_eq!(org.selection, vec![0, 2, 4]);
        org.invert_selection();
        assert_eq!(org.selection, vec![1, 3]);
        org.anchor = Some(1);
        org.focus = 1;
        assert_eq!(org.focus, 1);
    }

    #[test]
    fn dragging_selected_pages_computes_remaining_slot() {
        let selected: HashSet<u32> = [0, 1].into_iter().collect();
        // Pages 1 and 2 moved to the end of a five-page document: slot 3.
        assert_eq!(insertion_dest(5, &selected), 3);
        let empty = HashSet::new();
        assert_eq!(insertion_dest(0, &empty), 0);
        // Moving pages after the slot keeps the slot unchanged.
        let later: HashSet<u32> = [3, 4].into_iter().collect();
        assert_eq!(insertion_dest(2, &later), 2);
    }

    #[test]
    fn organizer_geometry_scales_with_dpi() {
        assert_eq!(Organizer::px(96, 16), 16);
        assert_eq!(Organizer::px(120, 16), 20);
        assert_eq!(Organizer::px(144, 16), 24);
        assert_eq!(Organizer::px(96, 148), 148);
    }

    #[test]
    fn page_info_and_edited_state_update_organizer() {
        let mut org = Organizer::new(
            1,
            PathBuf::from("a.pdf"),
            PathBuf::from("a.pdf"),
            0,
            false,
            None,
        );
        let info = Ticket {
            document: 1,
            generation: GENERATION_BASE,
            request: 2,
        };
        let pages = vec![
            PageInfoEntry {
                width_points: 300.0,
                height_points: 400.0,
                rotation: 0,
            };
            5
        ];
        org.receive(
            ResultMessage::PageInfo {
                id: info,
                result: Ok(pages),
            },
            None,
        );
        assert_eq!(org.pages.len(), 5);
        assert_eq!(org.state.page_count, 5);
        assert!(!org.dirty());
        let edit = Ticket {
            document: 1,
            generation: GENERATION_BASE,
            request: 3,
        };
        let state = EditState {
            page_count: 6,
            dirty: true,
            can_undo: true,
            can_redo: false,
            capabilities: Capabilities {
                edit: true,
                ..Capabilities::default()
            },
        };
        org.receive(
            ResultMessage::Edited {
                id: edit,
                result: Ok(()),
                state,
            },
            None,
        );
        assert!(org.dirty());
        assert!(org.state.can_undo);
        assert!(org.title().contains('•'));
    }

    #[test]
    fn toolbar_layout_keeps_every_action_reachable_at_all_scales() {
        for dpi in [96, 120, 144, 192] {
            for width in [Organizer::px(dpi, 640), Organizer::px(dpi, 1024)] {
                let (buttons, height) = Organizer::toolbar_layout(false, dpi, width);
                assert_eq!(buttons.len(), ACTIONS.len(), "dpi={dpi} width={width}");
                assert!(height >= Organizer::px(dpi, TOOLBAR_H));
                for (_, rect) in buttons {
                    assert!(rect[0] >= 0 && rect[1] >= 0, "{rect:?}");
                    assert!(rect[2] <= width, "{rect:?} width={width}");
                    assert!(rect[3] <= height, "{rect:?} height={height}");
                }
            }
        }
    }

    #[test]
    fn edit_error_notice_survives_state_and_page_recovery() {
        let (jobs, requests) = mpsc::channel();
        let mut org = Organizer::new(
            1,
            PathBuf::from("a.pdf"),
            PathBuf::from("a.pdf"),
            0,
            false,
            Some(&jobs),
        );
        org.pending_state = None;
        org.pending_info = None;
        org.state.capabilities.edit = true;
        org.pages = vec![
            PageInfoEntry {
                width_points: 300.0,
                height_points: 400.0,
                rotation: 0,
            };
            5
        ];
        org.selection = vec![0];
        while requests.try_recv().is_ok() {}
        org.command(Action::RotateRight, Some(&jobs));
        let Request::SetPageRotation { id, .. } = requests.recv().unwrap() else {
            panic!("expected rotation request");
        };
        let page_count = org.pages.len() as u32;
        org.receive(
            ResultMessage::Edited {
                id,
                result: Err(PdfError::Backend(
                    "Auxiliary process did not answer in time and was terminated".into(),
                )),
                state: EditState {
                    page_count,
                    dirty: false,
                    can_undo: false,
                    can_redo: false,
                    capabilities: Capabilities {
                        edit: true,
                        ..Capabilities::default()
                    },
                },
            },
            Some(&jobs),
        );
        let notice = org.notice.clone().expect("error notice");
        assert!(notice.contains("falló"), "{notice}");
        assert!(notice.contains("último estado válido"), "{notice}");
        let Request::DocumentState { id: state_id, .. } = requests.recv().unwrap() else {
            panic!("expected state recovery request");
        };
        org.receive(
            ResultMessage::Edited {
                id: state_id,
                result: Ok(()),
                state: EditState {
                    page_count,
                    dirty: false,
                    can_undo: false,
                    can_redo: false,
                    capabilities: Capabilities {
                        edit: true,
                        ..Capabilities::default()
                    },
                },
            },
            Some(&jobs),
        );
        let Request::PageInfo { id: info_id, .. } = requests.recv().unwrap() else {
            panic!("expected page info recovery request");
        };
        org.receive(
            ResultMessage::PageInfo {
                id: info_id,
                result: Ok(vec![
                    PageInfoEntry {
                        width_points: 300.0,
                        height_points: 400.0,
                        rotation: 0,
                    };
                    5
                ]),
            },
            Some(&jobs),
        );
        assert_eq!(org.notice.as_deref(), Some(notice.as_str()));
        assert!(!org.busy());
    }
}
