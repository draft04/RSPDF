//! Backend-independent text model, search and selection geometry.
//!
//! Text rectangles use normalised page coordinates (0..=1) with the origin at
//! the top-left of the displayed page, after page rotation. The UI maps them
//! to the displayed bitmap without touching PDF coordinates or engine handles.

/// Maximum characters (UTF-16 code units) accepted for one page.
pub const MAX_CHARS_PER_PAGE: usize = 200_000;
/// Maximum normalised text bytes accepted for one page.
pub const MAX_TEXT_BYTES_PER_PAGE: usize = 8 * 1024 * 1024;
/// Maximum highlight rectangles returned for one selection or match range.
pub const MAX_HIGHLIGHT_RECTS: usize = 2048;
/// Maximum query length in UTF-16 code units.
pub const MAX_QUERY_CHARS: usize = 128;
/// Maximum number of matches kept for one search.
pub const MAX_MATCHES: usize = 10_000;
/// Maximum bytes exported for one document.
pub const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

/// A rectangle in normalised displayed-page coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl TextRect {
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.left.is_finite()
            && self.top.is_finite()
            && self.right.is_finite()
            && self.bottom.is_finite()
            && self.left >= 0.0
            && self.top >= 0.0
            && self.right <= 1.0
            && self.bottom <= 1.0
            && self.right > self.left
            && self.bottom > self.top
    }

    #[must_use]
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    #[must_use]
    pub fn expanded(self, x: f64, y: f64) -> Self {
        Self {
            left: (self.left - x).max(0.0),
            top: (self.top - y).max(0.0),
            right: (self.right + x).min(1.0),
            bottom: (self.bottom + y).min(1.0),
        }
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// One UTF-16 code unit with the geometry of its glyph on the displayed page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextChar {
    pub unicode: u32,
    pub rect: Option<TextRect>,
}

/// Text and per-code-unit geometry for one page.
/// Groups selected character boxes into line rectangles in normalized page
/// coordinates. Adjacent characters on the same line merge into one box so a
/// multi-line selection produces one quad per line, not one giant rectangle.
#[must_use]
pub fn selection_rects(text: &TextPage, start: usize, end: usize) -> Vec<TextRect> {
    // Same half-open range convention as `selection_text` and `highlight_rects`.
    let start = start.min(text.chars.len());
    let end = end.clamp(start, text.chars.len());
    if start == end {
        return Vec::new();
    }
    struct Run {
        rect: TextRect,
        last: TextRect,
        /// None until a second character reveals the text direction.
        vertical: Option<bool>,
    }
    let center = |rect: TextRect| {
        (
            (rect.left + rect.right) * 0.5,
            (rect.top + rect.bottom) * 0.5,
        )
    };
    let mut runs: Vec<Run> = Vec::new();
    for entry in &text.chars[start..end] {
        let Some(rect) = entry.rect.filter(|rect| rect.is_valid()) else {
            continue;
        };
        let mut merged = false;
        if let Some(run) = runs.last_mut() {
            let (last_x, last_y) = center(run.last);
            let (x, y) = center(rect);
            let vertical = run
                .vertical
                .unwrap_or_else(|| (y - last_y).abs() > (x - last_x).abs());
            let same_line = if vertical {
                // Rotated text: characters stack along y in a narrow column.
                x >= run.rect.left - 0.02
                    && x <= run.rect.right + 0.02
                    && rect.top <= run.last.bottom + 0.06
                    && rect.bottom >= run.last.top - 0.06
            } else {
                // Horizontal text: characters advance along x in a row.
                let overlap = rect.bottom.min(run.rect.bottom) - rect.top.max(run.rect.top);
                let min_height = (rect.bottom - rect.top)
                    .min(run.rect.bottom - run.rect.top)
                    .max(1e-9);
                overlap >= min_height * 0.25
                    && rect.left <= run.last.right + 0.06
                    && rect.right >= run.last.left - 0.06
            };
            if same_line {
                run.rect = run.rect.union(rect);
                run.last = rect;
                run.vertical = Some(vertical);
                merged = true;
            }
        }
        if !merged {
            if runs.len() >= MAX_HIGHLIGHT_RECTS {
                break;
            }
            runs.push(Run {
                rect,
                last: rect,
                vertical: None,
            });
        }
    }
    let mut lines: Vec<TextRect> = runs.into_iter().map(|run| run.rect).collect();
    lines.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.left.total_cmp(&b.left)));
    lines
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextPage {
    pub page: u32,
    pub width_points: f64,
    pub height_points: f64,
    pub chars: Vec<TextChar>,
}

impl TextPage {
    /// Rejects empty results silently only when the page truly has no text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    #[must_use]
    pub fn char_count(&self) -> usize {
        self.chars.len()
    }

    fn push_units(&self, start: usize, end: usize, output: &mut String) {
        let mut utf16 = Vec::with_capacity(end.saturating_sub(start));
        let flush = |utf16: &mut Vec<u16>, output: &mut String| {
            if !utf16.is_empty() {
                output.push_str(&String::from_utf16_lossy(utf16));
                utf16.clear();
            }
        };
        for entry in &self.chars[start..end] {
            if entry.unicode <= 0xFFFF {
                utf16.push(entry.unicode as u16);
            } else if let Some(ch) = char::from_u32(entry.unicode) {
                flush(&mut utf16, output);
                output.push(ch);
            }
        }
        flush(&mut utf16, output);
    }

    /// Plain text for the whole page. Line endings are normalised to `\n`.
    #[must_use]
    pub fn text(&self) -> String {
        let mut raw = String::new();
        self.push_units(0, self.chars.len(), &mut raw);
        normalize_newlines(&raw)
    }

    /// Text for the half-open character index range `[start, end)`.
    #[must_use]
    pub fn selection_text(&self, start: usize, end: usize) -> String {
        let start = start.min(self.chars.len());
        let end = end.clamp(start, self.chars.len());
        let mut raw = String::new();
        self.push_units(start, end, &mut raw);
        normalize_newlines(&raw)
    }

    /// Whether a character participates in word matching.
    #[must_use]
    pub fn is_word_char(&self, index: usize) -> bool {
        self.chars
            .get(index)
            .and_then(|entry| char::from_u32(entry.unicode))
            .is_some_and(char::is_alphanumeric)
    }

    /// Finds character index at a normalised point, optionally with tolerance.
    #[must_use]
    pub fn char_at(&self, x: f64, y: f64, tolerance: f64) -> Option<usize> {
        if !(x.is_finite() && y.is_finite() && tolerance.is_finite() && tolerance >= 0.0) {
            return None;
        }
        let mut best: Option<(f64, usize)> = None;
        for (index, entry) in self.chars.iter().enumerate() {
            let Some(rect) = entry.rect else {
                continue;
            };
            let hit = rect.expanded(tolerance, tolerance);
            if hit.contains(x, y) {
                let cx = (rect.left + rect.right) * 0.5;
                let cy = (rect.top + rect.bottom) * 0.5;
                let distance = (x - cx).powi(2) + (y - cy).powi(2);
                if best.is_none_or(|(seen, _)| distance < seen) {
                    best = Some((distance, index));
                }
            }
        }
        best.map(|(_, index)| index)
    }

    /// Closest character to a point, used while dragging outside a glyph.
    #[must_use]
    pub fn nearest_char(&self, x: f64, y: f64) -> Option<usize> {
        if !(x.is_finite() && y.is_finite()) {
            return None;
        }
        let mut best: Option<(f64, usize)> = None;
        for (index, entry) in self.chars.iter().enumerate() {
            let Some(rect) = entry.rect else {
                continue;
            };
            let dx = if x < rect.left {
                rect.left - x
            } else if x > rect.right {
                x - rect.right
            } else {
                0.0
            };
            let dy = if y < rect.top {
                rect.top - y
            } else if y > rect.bottom {
                y - rect.bottom
            } else {
                0.0
            };
            let distance = dx * dx + dy * dy;
            if best.is_none_or(|(seen, _)| distance < seen) {
                best = Some((distance, index));
            }
        }
        best.map(|(_, index)| index)
    }

    /// Converts a half-open character range into merged line rectangles.
    #[must_use]
    pub fn highlight_rects(&self, start: usize, end: usize) -> Vec<TextRect> {
        selection_rects(self, start, end)
    }

    /// Validates bounds after extraction.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(self.width_points.is_finite()
            && self.height_points.is_finite()
            && self.width_points > 0.0
            && self.height_points > 0.0)
        {
            return Err("Unsupported PDF page dimensions");
        }
        if self.chars.len() > MAX_CHARS_PER_PAGE {
            return Err("PDF page text exceeds supported bounds");
        }
        if self.text().len() > MAX_TEXT_BYTES_PER_PAGE {
            return Err("PDF page text exceeds supported byte bounds");
        }
        if self.chars.iter().any(|entry| {
            entry.rect.is_some_and(|rect| {
                !(rect.left.is_finite()
                    && rect.top.is_finite()
                    && rect.right.is_finite()
                    && rect.bottom.is_finite()
                    && rect.left >= -0.001
                    && rect.top >= -0.001
                    && rect.right <= 1.001
                    && rect.bottom <= 1.001
                    && rect.right >= rect.left
                    && rect.bottom >= rect.top)
            })
        }) {
            return Err("Invalid PDF text geometry");
        }
        Ok(())
    }
}

fn normalize_newlines(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                output.push('\n');
            }
            '\0' => output.push('\u{FFFD}'),
            other => output.push(other),
        }
    }
    output
}

/// Search options supplied by the interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub match_case: bool,
    pub whole_word: bool,
}

impl SearchQuery {
    /// Validates query bounds before sending a request to the worker.
    pub fn new(
        text: impl Into<String>,
        match_case: bool,
        whole_word: bool,
    ) -> Result<Self, &'static str> {
        let text = text.into();
        let units = text.encode_utf16().count();
        if units == 0 {
            return Err("Empty search query");
        }
        if units > MAX_QUERY_CHARS {
            return Err("Search query is too long");
        }
        if text.chars().any(char::is_control) {
            return Err("Search query has control characters");
        }
        Ok(Self {
            text,
            match_case,
            whole_word,
        })
    }
}

/// A search match as page and half-open character range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextMatch {
    pub page: u32,
    pub start: usize,
    pub count: usize,
}

#[derive(Clone, Debug)]
struct FoldedChar {
    ch: char,
    source: usize,
    count: usize,
}

fn fold_text(units: &[TextChar], match_case: bool) -> Vec<FoldedChar> {
    let mut folded = Vec::new();
    let mut i = 0;
    while i < units.len() {
        // Decode UTF-16 surrogate pairs into a single Unicode scalar.
        let (ch, consumed) = if i + 1 < units.len()
            && (0xD800..=0xDBFF).contains(&units[i].unicode)
            && (0xDC00..=0xDFFF).contains(&units[i + 1].unicode)
        {
            let high = units[i].unicode - 0xD800;
            let low = units[i + 1].unicode - 0xDC00;
            let codepoint = 0x10000 + (high << 10) + low;
            let ch = char::from_u32(codepoint).unwrap_or('\u{FFFD}');
            (ch, 2)
        } else if let Some(ch) = char::from_u32(units[i].unicode) {
            (ch, 1)
        } else {
            i += 1;
            continue;
        };
        if match_case {
            folded.push(FoldedChar {
                ch,
                source: i,
                count: consumed,
            });
        } else {
            for lower in ch.to_lowercase() {
                folded.push(FoldedChar {
                    ch: lower,
                    source: i,
                    count: consumed,
                });
            }
        }
        i += consumed;
    }
    folded
}

/// Finds non-overlapping matches within a page. Supports simple Unicode
/// lowercase folding, not full case folding or normalisation.
#[must_use]
pub fn find_matches(page: &TextPage, query: &SearchQuery, limit: usize) -> Vec<TextMatch> {
    if limit == 0 {
        return Vec::new();
    }
    let needle = if query.match_case {
        query.text.chars().collect::<Vec<_>>()
    } else {
        query.text.chars().flat_map(char::to_lowercase).collect()
    };
    if needle.is_empty() {
        return Vec::new();
    }
    let haystack = fold_text(&page.chars, query.match_case);
    if haystack.len() < needle.len() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    let mut index = 0;
    while index + needle.len() <= haystack.len() && matches.len() < limit {
        let hit = haystack[index..index + needle.len()]
            .iter()
            .zip(&needle)
            .all(|(item, wanted)| item.ch == *wanted);
        if hit {
            let start = haystack[index].source;
            let end = haystack[index + needle.len() - 1].source
                + haystack[index + needle.len() - 1].count;
            let boundary_ok = !query.whole_word
                || (!start
                    .checked_sub(1)
                    .is_some_and(|left| page.is_word_char(left))
                    && !page.is_word_char(end));
            if boundary_ok {
                matches.push(TextMatch {
                    page: page.page,
                    start,
                    count: end - start,
                });
                index += needle.len();
                continue;
            }
        }
        index += 1;
    }
    matches
}

/// Finds the word around a character index for double-click selection.
#[must_use]
pub fn word_at(page: &TextPage, index: usize) -> Option<(usize, usize)> {
    if index >= page.chars.len() || !page.is_word_char(index) {
        return None;
    }
    let mut start = index;
    while start > 0 && page.is_word_char(start - 1) {
        start -= 1;
    }
    let mut end = index + 1;
    while end < page.chars.len() && page.is_word_char(end) {
        end += 1;
    }
    Some((start, end))
}

/// Normalises an arbitrary index pair into ordered selection bounds.
#[must_use]
pub fn selection_range(anchor: usize, focus: usize, count: usize) -> Option<(usize, usize)> {
    if count == 0 {
        return None;
    }
    let a = anchor.min(count - 1);
    let b = focus.min(count - 1);
    let (start, end) = if a <= b { (a, b + 1) } else { (b, a + 1) };
    (start < end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(chars: &[(u32, Option<[f64; 4]>)]) -> TextPage {
        TextPage {
            page: 0,
            width_points: 100.0,
            height_points: 100.0,
            chars: chars
                .iter()
                .map(|(unicode, rect)| TextChar {
                    unicode: *unicode,
                    rect: rect.map(|[left, top, right, bottom]| TextRect {
                        left,
                        top,
                        right,
                        bottom,
                    }),
                })
                .collect(),
        }
    }

    #[test]
    fn normalises_newlines_and_decodes_unicode_like_utf16() {
        let text = page(&[
            (0x45, None),
            (0xD83D, None),
            (0xDE00, None),
            (0x0D, None),
            (0x0A, None),
            (0x301, None),
        ]);
        assert_eq!(text.text(), "E😀\n\u{301}");
        assert_eq!(text.selection_text(1, 3), "😀");
        assert_eq!(text.selection_text(0, 1), "E");
    }

    #[test]
    fn finds_case_sensitive_insensitive_and_whole_word_matches() {
        let text = page(
            &"Alpha alpha ALPHA alphabet"
                .chars()
                .map(|ch| (u32::from(ch), None))
                .collect::<Vec<_>>(),
        );
        let insensitive = find_matches(
            &text,
            &SearchQuery::new("alpha", false, false).unwrap(),
            MAX_MATCHES,
        );
        assert_eq!(insensitive.len(), 4);
        let sensitive = find_matches(
            &text,
            &SearchQuery::new("alpha", true, false).unwrap(),
            MAX_MATCHES,
        );
        assert_eq!(sensitive.len(), 2);
        assert_eq!(sensitive[0].start, 6);
        assert_eq!(sensitive[1].start, 18);
        let whole = find_matches(
            &text,
            &SearchQuery::new("alpha", false, true).unwrap(),
            MAX_MATCHES,
        );
        assert_eq!(whole.len(), 3);
        assert_eq!(
            find_matches(&text, &SearchQuery::new("alpha", false, false).unwrap(), 2).len(),
            2
        );
        assert!(
            find_matches(
                &text,
                &SearchQuery::new("missing", false, false).unwrap(),
                MAX_MATCHES
            )
            .is_empty()
        );
    }

    #[test]
    fn validates_queries() {
        assert!(SearchQuery::new("", false, false).is_err());
        assert!(SearchQuery::new("a".repeat(MAX_QUERY_CHARS + 1), false, false).is_err());
        assert!(SearchQuery::new("a\nb", false, false).is_err());
        assert!(SearchQuery::new("ñ", false, false).is_ok());
    }

    #[test]
    fn highlights_selection_in_line_rectangles_and_hit_tests() {
        let text = page(&[
            (b'A' as u32, Some([0.10, 0.10, 0.18, 0.20])),
            (b'B' as u32, Some([0.18, 0.10, 0.26, 0.20])),
            (0x0A, None),
            (b'C' as u32, Some([0.10, 0.30, 0.18, 0.40])),
            (b'D' as u32, Some([0.18, 0.30, 0.26, 0.40])),
            (b'E' as u32, Some([0.26, 0.30, 0.34, 0.40])),
        ]);
        let rects = text.highlight_rects(0, 6);
        assert_eq!(rects.len(), 2);
        assert!((rects[0].left - 0.10).abs() < 1e-9);
        assert!((rects[0].right - 0.26).abs() < 1e-9);
        assert!((rects[1].right - 0.34).abs() < 1e-9);
        assert_eq!(text.char_at(0.14, 0.15, 0.0), Some(0));
        assert_eq!(text.char_at(0.22, 0.15, 0.0), Some(1));
        assert_eq!(text.nearest_char(0.99, 0.99), Some(5));
        assert_eq!(word_at(&text, 2), None);
        assert_eq!(word_at(&text, 1), Some((0, 2)));
        let word = page(&[
            (b'a' as u32, None),
            (b'b' as u32, None),
            (b' ' as u32, None),
            (b'c' as u32, None),
        ]);
        assert_eq!(word_at(&word, 1), Some((0, 2)));
        assert_eq!(selection_range(4, 2, 3), Some((2, 3)));
        assert_eq!(selection_range(0, 0, 3), Some((0, 1)));
        assert_eq!(selection_range(0, 0, 0), None);
    }

    #[test]
    fn groups_selection_boxes_into_lines() {
        let text = page(&[
            (b'A' as u32, Some([0.1, 0.1, 0.2, 0.2])),
            (b'B' as u32, Some([0.2, 0.1, 0.3, 0.2])),
            (b'C' as u32, Some([0.1, 0.3, 0.4, 0.4])),
        ]);
        assert_eq!(selection_rects(&text, 0, 3).len(), 2);
        let rects = selection_rects(&text, 0, 3);
        assert!((rects[0].left - 0.1).abs() < 1e-9 && (rects[0].right - 0.3).abs() < 1e-9);
        assert!((rects[1].top - 0.3).abs() < 1e-9 && (rects[1].right - 0.4).abs() < 1e-9);
        assert_eq!(selection_rects(&text, 0, 1).len(), 1);
        assert!(selection_rects(&text, 0, 0).is_empty());
    }

    #[test]
    fn groups_rotated_selection_columns_without_fragmenting() {
        // Rotated 90 degrees: each text line is a column of stacked glyph boxes.
        let mut chars = Vec::new();
        for column in 0..3 {
            for row in 0..4 {
                chars.push((
                    b'A' as u32,
                    Some([
                        0.70 - column as f64 * 0.04,
                        0.10 + row as f64 * 0.015,
                        0.73 - column as f64 * 0.04,
                        0.115 + row as f64 * 0.015,
                    ]),
                ));
            }
        }
        let text = page(&chars);
        let rects = selection_rects(&text, 0, 12);
        assert_eq!(rects.len(), 3, "{rects:?}");
        assert!(rects.iter().all(|rect| rect.bottom - rect.top > 0.05));
        // Selecting two lines yields two column boxes, not per-glyph fragments.
        assert_eq!(selection_rects(&text, 0, 8).len(), 2);
    }

    #[test]
    fn validates_bounds_and_extreme_geometry() {
        let mut text = page(&[(b'A' as u32, Some([0.1, 0.1, 0.2, 0.2]))]);
        assert!(text.validate().is_ok());
        text.chars[0].rect = Some(TextRect {
            left: -0.2,
            top: 0.0,
            right: 0.5,
            bottom: 0.5,
        });
        assert!(text.validate().is_err());
        let mut huge = page(&[]);
        huge.width_points = f64::NAN;
        assert!(huge.validate().is_err());
    }
}
