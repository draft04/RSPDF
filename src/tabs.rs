use std::path::{Path, PathBuf};

pub type DocId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub document: DocId,
    pub generation: u64,
    pub request: u64,
}

impl Ticket {
    pub fn matches(self, active: Option<DocId>, generation: u64, request: u64) -> bool {
        active == Some(self.document) && self.generation == generation && self.request == request
    }
}

/// Scalar state only. Inactive documents hold neither bitmaps nor engine handles.
#[derive(Default)]
pub struct View {
    pub page: u32,
    pub count: Option<u32>,
    pub zoom: i32,
    pub offset: i32,
    pub left: i32,
    pub error: Option<String>,
}

pub struct Tab {
    pub id: DocId,
    pub path: PathBuf,
    pending_record: bool,
    saved: View,
}

#[derive(Default)]
pub struct Tabs {
    pub items: Vec<Tab>,
    pub active: Option<DocId>,
    next: DocId,
}

impl Tabs {
    pub fn find_or_insert(&mut self, path: PathBuf) -> DocId {
        if let Some(tab) = self.items.iter().find(|tab| tab.path == path) {
            return tab.id;
        }
        self.next += 1;
        self.items.push(Tab {
            id: self.next,
            path,
            pending_record: true,
            saved: View::default(),
        });
        self.next
    }

    /// Marks an explicitly opened tab so its next successful page records history.
    pub fn mark_record(&mut self, id: DocId) {
        if let Some(tab) = self.items.iter_mut().find(|tab| tab.id == id) {
            tab.pending_record = true;
        }
    }

    pub fn take_record(&mut self, id: DocId) -> bool {
        self.items
            .iter_mut()
            .find(|tab| tab.id == id)
            .is_some_and(|tab| std::mem::replace(&mut tab.pending_record, false))
    }

    /// Saves the active view and returns to the empty/Home state.
    pub fn park(&mut self, view: &mut View) {
        if let Some(current) = self
            .items
            .iter_mut()
            .find(|tab| Some(tab.id) == self.active)
        {
            current.saved = std::mem::take(view);
        }
        self.active = None;
        *view = View::default();
    }

    pub fn path(&self) -> Option<&Path> {
        self.items
            .iter()
            .find(|tab| Some(tab.id) == self.active)
            .map(|tab| tab.path.as_path())
    }

    pub fn activate(&mut self, id: DocId, view: &mut View) -> bool {
        if self.active == Some(id) {
            return false;
        }
        let Some(target) = self.items.iter().position(|tab| tab.id == id) else {
            return false;
        };
        if let Some(current) = self
            .items
            .iter_mut()
            .find(|tab| Some(tab.id) == self.active)
        {
            current.saved = std::mem::take(view);
        }
        *view = std::mem::take(&mut self.items[target].saved);
        self.active = Some(id);
        true
    }

    /// Returns whether the active view changed.
    pub fn close(&mut self, id: DocId, view: &mut View) -> bool {
        let Some(index) = self.items.iter().position(|tab| tab.id == id) else {
            return false;
        };
        self.items.remove(index);
        if self.active != Some(id) {
            return false;
        }
        self.active = None;
        *view = View::default();
        if let Some(tab) = self
            .items
            .get(index.min(self.items.len().saturating_sub(1)))
        {
            self.activate(tab.id, view);
        }
        true
    }

    pub fn adjacent(&self, reverse: bool) -> Option<DocId> {
        let count = self.items.len();
        if count == 0 {
            return None;
        }
        let Some(index) = self
            .items
            .iter()
            .position(|tab| Some(tab.id) == self.active)
        else {
            return Some(self.items[if reverse { count - 1 } else { 0 }].id);
        };
        let next = if reverse {
            (index + count - 1) % count
        } else {
            (index + 1) % count
        };
        Some(self.items[next].id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_view_state_and_identity_between_activations() {
        let mut tabs = Tabs::default();
        let mut view = View::default();
        let a = tabs.find_or_insert("a.pdf".into());
        tabs.activate(a, &mut view);
        view.page = 2;
        view.zoom = 150;
        view.offset = 240;
        let b = tabs.find_or_insert("b.pdf".into());
        assert_ne!(a, b);
        tabs.activate(b, &mut view);
        assert_eq!((view.page, view.zoom), (0, 0));
        view.zoom = -1;
        tabs.activate(a, &mut view);
        assert_eq!((view.page, view.zoom, view.offset), (2, 150, 240));
        assert_eq!(tabs.find_or_insert("a.pdf".into()), a);
        assert_eq!(tabs.adjacent(false), Some(b));
        assert_eq!(tabs.adjacent(true), Some(b));
    }

    #[test]
    fn adjacent_from_home_selects_first_or_last_and_none_is_inert() {
        let mut tabs = Tabs::default();
        assert_eq!(tabs.adjacent(false), None);
        assert_eq!(tabs.adjacent(true), None);
        let mut view = View::default();
        let a = tabs.find_or_insert("a.pdf".into());
        let b = tabs.find_or_insert("b.pdf".into());
        let c = tabs.find_or_insert("c.pdf".into());
        tabs.activate(b, &mut view);
        view.page = 2;
        view.zoom = 150;
        view.offset = 80;
        tabs.park(&mut view);
        assert_eq!(tabs.active, None);
        assert_eq!(tabs.adjacent(false), Some(a));
        assert_eq!(tabs.adjacent(true), Some(c));
        assert!(tabs.activate(tabs.adjacent(false).unwrap(), &mut view));
        assert_eq!((view.page, view.zoom, view.offset), (0, 0, 0));
        assert!(tabs.activate(b, &mut view));
        assert_eq!((view.page, view.zoom, view.offset), (2, 150, 80));
    }

    #[test]
    fn closes_inactive_then_selects_neighbor_and_clears_last_tab() {
        let mut tabs = Tabs::default();
        let mut view = View::default();
        let a = tabs.find_or_insert("a.pdf".into());
        let b = tabs.find_or_insert("b.pdf".into());
        let c = tabs.find_or_insert("c.pdf".into());
        tabs.activate(b, &mut view);
        view.page = 7;
        assert!(!tabs.close(a, &mut view));
        assert_eq!((tabs.active, view.page), (Some(b), 7));
        assert!(tabs.close(b, &mut view));
        assert_eq!((tabs.active, view.page), (Some(c), 0));
        assert!(tabs.close(c, &mut view));
        assert_eq!(tabs.active, None);
        assert!(tabs.items.is_empty());
        assert_ne!(tabs.find_or_insert("a.pdf".into()), a);
    }

    #[test]
    fn rejects_results_across_documents_generations_and_requests() {
        let current = Ticket {
            document: 2,
            generation: 5,
            request: 7,
        };
        assert!(current.matches(Some(2), 5, 7));
        assert!(!current.matches(None, 5, 7));
        assert!(!current.matches(Some(1), 5, 7));
        assert!(!current.matches(Some(2), 6, 7));
        assert!(!current.matches(Some(2), 5, 9));
    }
}
