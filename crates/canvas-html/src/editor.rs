//! Stateful inline text editing for one HTML text run.
//!
//! [`InlineTextEditor`] holds the decoded text of an element's primary text run
//! (see [`SourceElement::text_span`]) while the user types on the canvas. It
//! handles caret movement, selection, word jumps, clipboard helpers and IME
//! preedit, and only ever places the caret on grapheme-cluster boundaries, so
//! Cyrillic (including decomposed `и` + U+0306), combining marks, emoji ZWJ
//! sequences, skin tones and flags are never split. Committing goes through
//! [`patch_text`], which rewrites only the changed bytes of the source file.

use std::borrow::Cow;
use std::path::PathBuf;

use canvas_model::types::{ByteSpan, Rect};

use crate::patch::{PatchError, PatchResult, check_span, patch_text, sha256_hex, write_atomic};
use crate::source_map::{SourceElement, collapse_ws, normalize_text};

const MAX_INLINE_UNDO: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditSnap {
    buffer: String,
    cursor: usize,
    anchor: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Insert,
    Backspace,
    Delete,
    Other,
}

/// Live editing state for the text of one element in one artboard file.
#[derive(Debug, Clone)]
pub struct InlineTextEditor {
    pub artboard_id: String,
    pub file_path: PathBuf,
    pub selector: String,
    /// Raw source span being edited (updated by [`InlineTextEditor::mark_committed`]).
    pub text_span: ByteSpan,
    /// Decoded text as it was when editing started (or at the last commit).
    pub original_text: String,
    /// Committed (non-IME) text being edited.
    pub buffer: String,
    /// Caret byte offset into `buffer` (always a grapheme boundary).
    pub cursor: usize,
    /// Selection anchor byte offset; the selection is `anchor..cursor` (either order).
    pub anchor: Option<usize>,
    /// Uncommitted IME composition shown at the caret.
    pub preedit: Option<String>,
    /// Element box in artboard CSS px (for caret / overlay placement).
    pub rect: Rect,
    /// The font file the element's text is set in ([`crate::ArtboardDoc::text_face`]), so the
    /// editor can show it in a face the system does not know by name. Not part of equality.
    pub face: Option<peniko::FontData>,
    undo_stack: Vec<EditSnap>,
    redo_stack: Vec<EditSnap>,
    last_edit_kind: Option<EditKind>,
}

impl PartialEq for InlineTextEditor {
    fn eq(&self, other: &Self) -> bool {
        self.artboard_id == other.artboard_id
            && self.file_path == other.file_path
            && self.selector == other.selector
            && self.text_span == other.text_span
            && self.original_text == other.original_text
            && self.buffer == other.buffer
            && self.cursor == other.cursor
            && self.anchor == other.anchor
            && self.preedit == other.preedit
            && self.rect == other.rect
    }
}

impl InlineTextEditor {
    /// Starts editing `original_text` with the caret at the end.
    pub fn new(
        artboard_id: impl Into<String>,
        file_path: impl Into<PathBuf>,
        selector: impl Into<String>,
        text_span: ByteSpan,
        original_text: impl Into<String>,
        rect: Rect,
    ) -> Self {
        let original_text = original_text.into();
        Self {
            artboard_id: artboard_id.into(),
            file_path: file_path.into(),
            selector: selector.into(),
            text_span,
            cursor: original_text.len(),
            buffer: original_text.clone(),
            original_text,
            anchor: None,
            preedit: None,
            rect,
            face: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit_kind: None,
        }
    }

    /// An editor for text that does not live in an artboard's source, such as a note on the
    /// board: the same buffer, caret, selection, undo and input-method handling, with the
    /// source fields left empty. `owner` names what is edited and is kept in `artboard_id`.
    pub fn plain(owner: impl Into<String>, text: impl Into<String>) -> Self {
        Self::new(
            owner,
            PathBuf::new(),
            "",
            ByteSpan::default(),
            text,
            Rect::default(),
        )
    }

    /// Starts editing a source-mapped element; `None` unless it has editable text.
    pub fn from_element(
        artboard_id: impl Into<String>,
        file_path: impl Into<PathBuf>,
        elem: &SourceElement,
        rect: Rect,
    ) -> Option<Self> {
        if !elem.editable_text {
            return None;
        }
        let span = elem.text_span?;
        let text = elem.text_preview.clone()?;
        Some(Self::new(
            artboard_id,
            file_path,
            elem.selector.clone(),
            span,
            text,
            rect,
        ))
    }

    // -- invariants ---------------------------------------------------------

    fn clamp(&self, offset: usize) -> usize {
        floor_char_boundary(&self.buffer, offset.min(self.buffer.len()))
    }

    /// Re-establishes `cursor`/`anchor` validity in case the public fields were set directly.
    fn normalize(&mut self) {
        self.cursor = self.clamp(self.cursor);
        self.anchor = self.anchor.map(|a| self.clamp(a));
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = self.clamp(pos);
        self.last_edit_kind = None;
    }

    fn record_undo(&mut self, kind: EditKind, force_boundary: bool) {
        let same_run = !force_boundary
            && self.last_edit_kind == Some(kind)
            && kind != EditKind::Other
            && !self.undo_stack.is_empty();
        if !same_run {
            let snap = EditSnap {
                buffer: self.buffer.clone(),
                cursor: self.cursor,
                anchor: self.anchor,
            };
            if self
                .undo_stack
                .last()
                .is_none_or(|last| last.buffer != snap.buffer)
            {
                self.undo_stack.push(snap);
                if self.undo_stack.len() > MAX_INLINE_UNDO {
                    self.undo_stack.remove(0);
                }
            }
        }
        self.redo_stack.clear();
        self.last_edit_kind = Some(kind);
    }

    fn delete_selection_raw(&mut self) -> bool {
        let Some((start, end)) = self.selected_range() else {
            self.anchor = None;
            return false;
        };
        self.buffer.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    // -- editing ------------------------------------------------------------

    /// Inserts typed or pasted text at the caret, replacing any selection and
    /// discarding any preedit. CR/CRLF become `\n`; other control characters
    /// (except tab) are dropped.
    pub fn insert_text(&mut self, s: &str) {
        self.normalize();
        self.preedit = None;
        let text = sanitize_input(s);
        let has_sel = self.selected_range().is_some();
        if text.is_empty() && !has_sel {
            self.anchor = None;
            return;
        }
        let multi_or_ws = text.chars().count() > 1 || text.chars().any(char::is_whitespace);
        let kind = if has_sel || multi_or_ws {
            EditKind::Other
        } else {
            EditKind::Insert
        };
        self.record_undo(kind, multi_or_ws || has_sel);
        self.delete_selection_raw();
        self.buffer.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.anchor = None;
    }

    /// Updates the IME composition. A non-empty preedit replaces the selection.
    pub fn set_preedit(&mut self, s: Option<String>) {
        self.normalize();
        match s.filter(|p| !p.is_empty()) {
            Some(p) => {
                if self.selected_range().is_some() {
                    self.record_undo(EditKind::Other, true);
                    self.delete_selection_raw();
                }
                self.preedit = Some(p);
            }
            None => self.preedit = None,
        }
    }

    /// Inserts the pending IME composition into the buffer.
    pub fn commit_preedit(&mut self) {
        if let Some(p) = self.preedit.take() {
            self.insert_text(&p);
        }
    }

    /// Deletes the selection, or the grapheme cluster before the caret.
    pub fn backspace(&mut self) {
        self.normalize();
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let start = prev_grapheme_boundary(&self.buffer, self.cursor);
        let removed_ws = self.buffer[start..self.cursor]
            .chars()
            .any(char::is_whitespace);
        self.record_undo(EditKind::Backspace, removed_ws);
        self.buffer.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Deletes the selection, or the grapheme cluster after the caret.
    pub fn delete_forward(&mut self) {
        self.normalize();
        if self.delete_selection() {
            return;
        }
        if self.cursor >= self.buffer.len() {
            return;
        }
        let end = next_grapheme_boundary(&self.buffer, self.cursor);
        let removed_ws = self.buffer[self.cursor..end]
            .chars()
            .any(char::is_whitespace);
        self.record_undo(EditKind::Delete, removed_ws);
        self.buffer.replace_range(self.cursor..end, "");
    }

    /// Deletes the selected text; returns whether anything was selected.
    pub fn delete_selection(&mut self) -> bool {
        self.normalize();
        if self.selected_range().is_none() {
            self.anchor = None;
            return false;
        }
        self.record_undo(EditKind::Other, true);
        self.delete_selection_raw()
    }

    /// Removes and returns the selected text (clipboard cut).
    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?.to_string();
        self.delete_selection();
        Some(text)
    }

    /// Undoes the last inline text edit step (grouped by word/action). Returns whether anything changed.
    pub fn undo(&mut self) -> bool {
        self.preedit = None;
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(EditSnap {
            buffer: std::mem::replace(&mut self.buffer, prev.buffer),
            cursor: self.cursor,
            anchor: self.anchor,
        });
        self.cursor = prev.cursor;
        self.anchor = prev.anchor;
        self.last_edit_kind = None;
        self.normalize();
        true
    }

    /// Redoes the last undone inline text edit step. Returns whether anything changed.
    pub fn redo(&mut self) -> bool {
        self.preedit = None;
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(EditSnap {
            buffer: std::mem::replace(&mut self.buffer, next.buffer),
            cursor: self.cursor,
            anchor: self.anchor,
        });
        self.cursor = next.cursor;
        self.anchor = next.anchor;
        self.last_edit_kind = None;
        self.normalize();
        true
    }

    /// Discards every edit and restores `original_text`.
    pub fn revert(&mut self) {
        self.buffer = self.original_text.clone();
        self.cursor = self.buffer.len();
        self.anchor = None;
        self.preedit = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_edit_kind = None;
    }

    // -- caret movement -----------------------------------------------------

    /// One grapheme left; without `extend`, a selection collapses to its start.
    pub fn move_left(&mut self, extend: bool) {
        self.normalize();
        if !extend && let Some((start, _)) = self.selected_range() {
            return self.move_to(start, false);
        }
        let pos = prev_grapheme_boundary(&self.buffer, self.cursor);
        self.move_to(pos, extend);
    }

    /// One grapheme right; without `extend`, a selection collapses to its end.
    pub fn move_right(&mut self, extend: bool) {
        self.normalize();
        if !extend && let Some((_, end)) = self.selected_range() {
            return self.move_to(end, false);
        }
        let pos = next_grapheme_boundary(&self.buffer, self.cursor);
        self.move_to(pos, extend);
    }

    /// To the start of the current or previous word (Option+Left).
    pub fn move_word_left(&mut self, extend: bool) {
        self.normalize();
        let base = match self.selected_range() {
            Some((start, _)) if !extend => start,
            _ => self.cursor,
        };
        let pos = word_start_before(&self.buffer, base);
        self.move_to(pos, extend);
    }

    /// To the end of the current or next word (Option+Right).
    pub fn move_word_right(&mut self, extend: bool) {
        self.normalize();
        let base = match self.selected_range() {
            Some((_, end)) if !extend => end,
            _ => self.cursor,
        };
        let pos = word_end_after(&self.buffer, base);
        self.move_to(pos, extend);
    }

    /// To the start of the current line (the buffer start for single-line text).
    pub fn move_home(&mut self, extend: bool) {
        self.normalize();
        let pos = self.buffer[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        self.move_to(pos, extend);
    }

    /// To the end of the current line (the buffer end for single-line text).
    pub fn move_end(&mut self, extend: bool) {
        self.normalize();
        let pos = self.buffer[self.cursor..]
            .find('\n')
            .map_or(self.buffer.len(), |i| self.cursor + i);
        self.move_to(pos, extend);
    }

    /// Places the caret at `offset` (e.g. from a Parley hit test), snapped to a grapheme boundary.
    pub fn set_cursor(&mut self, offset: usize, extend: bool) {
        self.normalize();
        let pos = snap_to_grapheme(&self.buffer, offset);
        self.move_to(pos, extend);
    }

    /// Selects everything.
    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.buffer.len();
    }

    /// Selects the word (or single non-word cluster) at `offset` (double-click).
    pub fn select_word_at(&mut self, offset: usize) {
        self.normalize();
        let s = &self.buffer;
        let at = snap_to_grapheme(s, offset);
        let (mut start, mut end) = (at, next_grapheme_boundary(s, at));
        if at == s.len() {
            if at == 0 {
                return;
            }
            (start, end) = (prev_grapheme_boundary(s, at), at);
        }
        if is_word_cluster(&s[start..end]) {
            while start > 0 {
                let p = prev_grapheme_boundary(s, start);
                if !is_word_cluster(&s[p..start]) {
                    break;
                }
                start = p;
            }
            while end < s.len() {
                let n = next_grapheme_boundary(s, end);
                if !is_word_cluster(&s[end..n]) {
                    break;
                }
                end = n;
            }
        }
        self.anchor = Some(start);
        self.cursor = end;
    }

    // -- queries ------------------------------------------------------------

    /// Selected byte range `(start, end)` in `buffer`, `None` when empty.
    pub fn selected_range(&self) -> Option<(usize, usize)> {
        let anchor = self.clamp(self.anchor?);
        let cursor = self.clamp(self.cursor);
        (anchor != cursor).then(|| (anchor.min(cursor), anchor.max(cursor)))
    }

    /// Selected text (clipboard copy).
    pub fn selected_text(&self) -> Option<&str> {
        self.selected_range().map(|(s, e)| &self.buffer[s..e])
    }

    /// Text to render: `buffer` with the IME preedit spliced in at the caret.
    pub fn display_text(&self) -> String {
        match self.preedit.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => {
                let at = self.clamp(self.cursor);
                let mut s = String::with_capacity(self.buffer.len() + p.len());
                s.push_str(&self.buffer[..at]);
                s.push_str(p);
                s.push_str(&self.buffer[at..]);
                s
            }
            None => self.buffer.clone(),
        }
    }

    /// Caret byte offset in [`Self::display_text`] (after any preedit).
    pub fn display_cursor(&self) -> usize {
        self.clamp(self.cursor) + self.preedit.as_deref().map_or(0, str::len)
    }

    /// Byte range of the preedit in [`Self::display_text`], for underlining.
    pub fn preedit_range(&self) -> Option<(usize, usize)> {
        let p = self.preedit.as_deref().filter(|p| !p.is_empty())?;
        let at = self.clamp(self.cursor);
        Some((at, at + p.len()))
    }

    /// True when the committed buffer differs from `original_text`.
    pub fn is_dirty(&self) -> bool {
        self.buffer != self.original_text
    }

    // -- write-back ---------------------------------------------------------

    /// `html` with the live display text (preedit included) spliced into `text_span`,
    /// for re-rendering the artboard while typing. The file is not touched.
    pub fn preview_html(&self, html: &str) -> Result<String, PatchError> {
        patch_text(html, self.text_span, &self.display_text()).map(|r| r.html)
    }

    /// Patches `buffer` into `html`.
    ///
    /// Fails with [`PatchError::StaleElement`] when the text at `text_span` no
    /// longer matches `original_text` (the file changed underneath the editor).
    /// Uncommitted preedit is not included; call [`Self::commit_preedit`] first.
    pub fn commit(&self, html: &str) -> Result<PatchResult, PatchError> {
        let span = self.text_span;
        check_span(html, span)?;
        let on_disk = collapse_ws(&normalize_text(&html[span.start..span.end], false));
        if on_disk != collapse_ws(&self.original_text) {
            return Err(PatchError::StaleElement(format!(
                "{}: text at {}..{} is now {on_disk:?}, expected {:?}",
                self.selector, span.start, span.end, self.original_text
            )));
        }
        if !self.is_dirty() {
            return Ok(PatchResult::unchanged(html, span));
        }
        patch_text(html, span, &self.buffer)
    }

    /// Re-bases the editor after a successful commit so editing can continue.
    pub fn mark_committed(&mut self, new_span: ByteSpan) {
        self.text_span = new_span;
        self.original_text = self.buffer.clone();
    }

    /// Reads `file_path`, commits, writes atomically when changed, and re-bases the
    /// editor. Returns the patch and the file's SHA-256 revision afterwards.
    pub fn commit_to_file(&mut self) -> Result<(PatchResult, String), PatchError> {
        let html = std::fs::read_to_string(&self.file_path)?;
        let result = self.commit(&html)?;
        let revision = if result.changed {
            write_atomic(&self.file_path, &result.html)?
        } else {
            sha256_hex(&html)
        };
        self.mark_committed(result.new_span);
        Ok((result, revision))
    }
}

// ---------------------------------------------------------------------------
// Input sanitizing
// ---------------------------------------------------------------------------

fn sanitize_input(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Cow::Borrowed(s);
    }
    let unified = s.replace("\r\n", "\n").replace('\r', "\n");
    Cow::Owned(
        unified
            .chars()
            .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Grapheme clusters (simplified UAX #29, no tables needed)
// ---------------------------------------------------------------------------

const ZWJ: char = '\u{200D}';

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Characters that attach to the preceding cluster (Grapheme_Extend + SpacingMark subset).
fn is_extend(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F       // combining diacritics (Latin, Cyrillic й/ё decomposed)
        | 0x0483..=0x0489     // Cyrillic combining marks
        | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7
        | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8 | 0x06EA..=0x06ED
        | 0x0900..=0x0903 | 0x093A..=0x094F | 0x0951..=0x0957 | 0x0962..=0x0963
        | 0x0981..=0x0983 | 0x09BC | 0x09BE..=0x09CD | 0x09D7 | 0x09E2..=0x09E3
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E
        | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
        | 0x200C              // ZWNJ
        | 0x20D0..=0x20FF     // combining marks for symbols, incl. keycap U+20E3
        | 0x302A..=0x302F | 0x3099..=0x309A
        | 0xFE00..=0xFE0F     // variation selectors
        | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF   // emoji skin-tone modifiers
        | 0xE0020..=0xE007F   // emoji tag sequences
        | 0xE0100..=0xE01EF
    )
}

fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// Approximation of Extended_Pictographic (enough for ZWJ emoji sequences).
fn is_pictographic(c: char) -> bool {
    matches!(c as u32,
        0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x21AA
        | 0x231A..=0x23FF | 0x24C2 | 0x25AA..=0x25FE | 0x2600..=0x27BF | 0x2934..=0x2935
        | 0x2B05..=0x2B55 | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0x1F000..=0x1FAFF | 0x1FC00..=0x1FFFD
    )
}

/// Byte offset of the grapheme boundary after the cluster starting at (or containing) `i`.
pub fn next_grapheme_boundary(s: &str, i: usize) -> usize {
    let i = floor_char_boundary(s, i);
    let mut chars = s[i..].chars();
    let Some(first) = chars.next() else {
        return s.len();
    };
    let mut end = i + first.len_utf8();
    if first == '\r' {
        return if s[end..].starts_with('\n') {
            end + 1
        } else {
            end
        };
    }
    if first.is_control() {
        return end;
    }
    let mut prev = first;
    let mut awaiting_ri_pair = is_regional_indicator(first);
    for c in chars {
        // GB9 (Extend/ZWJ), GB11 (ZWJ × pictographic), GB12/13 (regional indicator pairs).
        let joins = if is_extend(c) || c == ZWJ || (prev == ZWJ && is_pictographic(c)) {
            true
        } else if awaiting_ri_pair && is_regional_indicator(prev) && is_regional_indicator(c) {
            awaiting_ri_pair = false;
            true
        } else {
            false
        };
        if !joins {
            break;
        }
        end += c.len_utf8();
        prev = c;
    }
    end
}

/// Byte offset of the last grapheme boundary strictly before `i` (0 at the start).
pub fn prev_grapheme_boundary(s: &str, i: usize) -> usize {
    let i = floor_char_boundary(s, i);
    if i == 0 {
        return 0;
    }
    // Any ASCII character other than the LF of a CRLF starts a cluster, so the
    // forward scan can begin at the nearest such byte instead of the string start.
    let b = s.as_bytes();
    let mut start = 0;
    let mut k = i;
    while k > 0 {
        k -= 1;
        if b[k] < 0x80 && !(b[k] == b'\n' && k > 0 && b[k - 1] == b'\r') {
            start = k;
            break;
        }
    }
    let mut boundary = start;
    loop {
        let next = next_grapheme_boundary(s, boundary);
        if next >= i || next == boundary {
            return boundary;
        }
        boundary = next;
    }
}

/// Largest grapheme boundary `<= offset`.
pub fn snap_to_grapheme(s: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(s, offset);
    if offset == 0 || offset == s.len() {
        return offset;
    }
    let before = prev_grapheme_boundary(s, offset);
    if next_grapheme_boundary(s, before) == offset {
        offset
    } else {
        before
    }
}

fn is_word_cluster(cluster: &str) -> bool {
    cluster
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn word_start_before(s: &str, mut pos: usize) -> usize {
    while pos > 0 {
        let p = prev_grapheme_boundary(s, pos);
        if is_word_cluster(&s[p..pos]) {
            break;
        }
        pos = p;
    }
    while pos > 0 {
        let p = prev_grapheme_boundary(s, pos);
        if !is_word_cluster(&s[p..pos]) {
            break;
        }
        pos = p;
    }
    pos
}

fn word_end_after(s: &str, mut pos: usize) -> usize {
    while pos < s.len() {
        let n = next_grapheme_boundary(s, pos);
        if is_word_cluster(&s[pos..n]) {
            break;
        }
        pos = n;
    }
    while pos < s.len() {
        let n = next_grapheme_boundary(s, pos);
        if !is_word_cluster(&s[pos..n]) {
            break;
        }
        pos = n;
    }
    pos
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_map::SourceMap;

    const OVERVIEW: &str = include_str!("../../../examples/demo-deck/02-overview.html");

    fn editor(text: &str) -> InlineTextEditor {
        InlineTextEditor::new(
            "2A",
            "/tmp/x.html",
            "p",
            ByteSpan::new(0, text.len()),
            text,
            Rect::default(),
        )
    }

    fn clusters(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < s.len() {
            let n = next_grapheme_boundary(s, i);
            out.push(&s[i..n]);
            i = n;
        }
        out
    }

    #[test]
    fn cyrillic_typing_and_deleting() {
        let mut e = editor("Привет");
        assert_eq!(e.cursor, "Привет".len());
        e.backspace();
        assert_eq!(e.buffer, "Приве");
        e.move_left(false);
        e.move_left(false);
        assert_eq!(&e.buffer[..e.cursor], "При");
        e.insert_text("ё");
        assert_eq!(e.buffer, "Приёве");
        e.delete_forward();
        assert_eq!(e.buffer, "Приёе");
        e.move_home(false);
        e.insert_text("«");
        e.move_end(false);
        e.insert_text("»");
        assert_eq!(e.buffer, "«Приёе»");
        assert!(e.is_dirty());
        e.revert();
        assert_eq!(e.buffer, "Привет");
        assert!(!e.is_dirty());
    }

    #[test]
    fn grapheme_clusters_are_never_split() {
        let decomposed = "и\u{306}"; // й as и + combining breve
        let family = "👨\u{200D}👩\u{200D}👧";
        let text = format!("a{decomposed}{family}🇰🇿🇷🇺👍🏽1\u{FE0F}\u{20E3}\r\nб");
        assert_eq!(
            clusters(&text),
            vec![
                "a",
                decomposed,
                family,
                "🇰🇿",
                "🇷🇺",
                "👍🏽",
                "1\u{FE0F}\u{20E3}",
                "\r\n",
                "б"
            ]
        );
        let mut e = editor(&text);
        let expected: Vec<&str> = clusters(&text).into_iter().rev().collect();
        for cluster in expected {
            let before = e.buffer.clone();
            e.backspace();
            assert_eq!(&before[e.buffer.len()..], cluster);
        }
        assert!(e.buffer.is_empty());

        let mut e = editor(&text);
        e.move_home(false);
        e.move_home(false);
        e.cursor = 0;
        let mut seen = Vec::new();
        while e.cursor < e.buffer.len() {
            let from = e.cursor;
            e.move_right(false);
            seen.push(e.buffer[from..e.cursor].to_string());
        }
        assert_eq!(seen, clusters(&text));
        while e.cursor > 0 {
            e.move_left(false);
            assert!(e.buffer.is_char_boundary(e.cursor));
        }
    }

    #[test]
    fn selection_extend_collapse_and_replace() {
        let mut e = editor("Город и район");
        e.move_left(true);
        e.move_left(true);
        assert_eq!(e.selected_text(), Some("он"));
        e.move_left(false);
        assert_eq!(e.selected_range(), None);
        assert_eq!(&e.buffer[e.cursor..], "он");
        e.select_all();
        assert_eq!(e.selected_text(), Some("Город и район"));
        e.insert_text("Лобби");
        assert_eq!(e.buffer, "Лобби");
        assert_eq!(e.cursor, "Лобби".len());
        e.move_word_left(true);
        assert_eq!(e.cut().as_deref(), Some("Лобби"));
        assert_eq!(e.buffer, "");
        e.backspace();
        e.delete_forward();
        assert_eq!(e.buffer, "");
    }

    #[test]
    fn word_movement_over_cyrillic_and_punctuation() {
        let mut e = editor("App — веб-приложение, для ЖК");
        e.move_word_left(false);
        assert_eq!(&e.buffer[e.cursor..], "ЖК");
        e.move_word_left(false);
        assert_eq!(&e.buffer[e.cursor..], "для ЖК");
        e.move_word_left(false);
        assert_eq!(&e.buffer[e.cursor..], "приложение, для ЖК");
        e.move_word_right(true);
        assert_eq!(e.selected_text(), Some("приложение"));
        e.move_word_right(false);
        assert_eq!(&e.buffer[e.cursor..], " ЖК");
        e.move_home(false);
        e.move_word_right(false);
        assert_eq!(&e.buffer[..e.cursor], "App");
        e.select_word_at("App — ве".len());
        assert_eq!(e.selected_text(), Some("веб"));
        e.select_word_at(e.buffer.len());
        assert_eq!(e.selected_text(), Some("ЖК"));
    }

    #[test]
    fn ime_preedit_display_and_commit() {
        let mut e = editor("Жилой");
        e.set_preedit(Some("ко".into()));
        assert_eq!(e.display_text(), "Жилойко");
        assert_eq!(e.preedit_range(), Some(("Жилой".len(), "Жилойко".len())));
        assert_eq!(e.display_cursor(), "Жилойко".len());
        assert!(!e.is_dirty(), "preedit is not committed text");
        e.set_preedit(Some(" комплекс".into()));
        e.commit_preedit();
        assert_eq!(e.buffer, "Жилой комплекс");
        assert_eq!(e.preedit, None);
        e.select_all();
        e.set_preedit(Some("Д".into()));
        assert_eq!(e.buffer, "", "preedit replaces the selection");
        e.set_preedit(None);
        assert_eq!(e.display_text(), "");
    }

    #[test]
    fn corrupted_fields_are_clamped_safely() {
        let mut e = editor("ЖК");
        e.cursor = 1; // inside 'Ж'
        e.anchor = Some(99);
        assert_eq!(e.selected_text(), Some("ЖК"));
        e.insert_text("x");
        assert_eq!(e.buffer, "x");
        e.set_cursor(0, false);
        e.insert_text("a\r\nb\u{7}c");
        assert_eq!(e.buffer, "a\nbcx");
        e.set_cursor(0, false);
        e.move_end(false);
        assert_eq!(&e.buffer[e.cursor..], "\nbcx");
        e.move_right(false);
        e.move_end(false);
        assert_eq!(e.cursor, e.buffer.len());
    }

    #[test]
    fn deterministic_fuzz_keeps_cursor_on_boundaries() {
        let pieces = [
            "ж",
            "й",
            "и\u{306}",
            "👨\u{200D}👩",
            "🇰🇿",
            " ",
            "a",
            "—",
            "\u{a0}",
        ];
        let mut e = editor("Где встретить гостей?");
        let mut seed: u64 = 0x5eed;
        for _ in 0..4000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let r = (seed >> 33) as usize;
            let extend = r & 1 == 1;
            match r % 13 {
                0 => e.insert_text(pieces[r % pieces.len()]),
                1 => e.backspace(),
                2 => e.delete_forward(),
                3 => e.move_left(extend),
                4 => e.move_right(extend),
                5 => e.move_word_left(extend),
                6 => e.move_word_right(extend),
                7 => e.move_home(extend),
                8 => e.move_end(extend),
                9 => e.set_preedit(Some(pieces[r % pieces.len()].to_string())),
                10 => e.commit_preedit(),
                11 => e.set_cursor(r % (e.buffer.len() + 3), extend),
                _ => e.select_word_at(r % (e.buffer.len() + 1)),
            }
            assert!(e.buffer.is_char_boundary(e.cursor));
            assert_eq!(
                snap_to_grapheme(&e.buffer, e.cursor),
                e.cursor,
                "cursor splits a cluster"
            );
            if let Some(a) = e.anchor {
                assert!(e.buffer.is_char_boundary(a));
            }
            let _ = e.display_text();
            let _ = e.selected_text();
        }
    }

    #[test]
    fn commit_patches_fixture_with_a_one_line_diff() {
        let map = SourceMap::parse(OVERVIEW);
        let elem = map
            .find_by_selector(".step-card:nth-of-type(3) .step-title")
            .unwrap();
        let mut e = InlineTextEditor::from_element(
            "2A",
            "02-overview.html",
            elem,
            Rect::new(0.0, 0.0, 300.0, 32.0),
        )
        .unwrap();
        assert_eq!(e.buffer, "Point");
        assert_eq!(e.selector, elem.selector);
        assert!(!e.commit(OVERVIEW).unwrap().changed);

        e.insert_text(" и лифты");
        let preview = e.preview_html(OVERVIEW).unwrap();
        assert!(preview.contains("<div class=\"step-title\">Point и лифты</div>"));
        let result = e.commit(OVERVIEW).unwrap();
        assert_eq!(result.html, preview);
        let diff: Vec<_> = OVERVIEW
            .lines()
            .zip(result.html.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(diff.len(), 1);
        assert_eq!(
            diff[0].1.trim(),
            "<div class=\"step-title\">Point и лифты</div>"
        );
        assert_eq!(OVERVIEW.lines().count(), result.html.lines().count());

        e.mark_committed(result.new_span);
        assert!(!e.is_dirty());
        e.move_word_left(false);
        e.backspace();
        e.insert_text("-");
        let second = e.commit(&result.html).unwrap();
        assert!(
            second
                .html
                .contains("<div class=\"step-title\">Point и-лифты</div>")
        );

        // A file edited underneath the editor is detected instead of clobbered.
        let other = OVERVIEW.replace(">Point<", ">Холл<");
        let stale = InlineTextEditor::from_element("2A", "02-overview.html", elem, Rect::default())
            .unwrap();
        let mut stale_dirty = stale.clone();
        stale_dirty.insert_text("!");
        assert!(matches!(
            stale_dirty.commit(&other),
            Err(PatchError::StaleElement(_)) | Err(PatchError::NotCharBoundary { .. })
        ));

        let head_title = map.find_by_selector("title").unwrap();
        assert!(InlineTextEditor::from_element("2A", "x", head_title, Rect::default()).is_none());
    }

    #[test]
    fn commit_to_file_writes_atomically() {
        let dir = std::env::temp_dir().join(format!("canvas-html-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("02-overview.html");
        std::fs::write(&path, OVERVIEW).unwrap();
        let map = SourceMap::parse(OVERVIEW);
        let elem = map.find_by_selector("span.nav-btn.active").unwrap();
        let mut e = InlineTextEditor::from_element("2A", &path, elem, Rect::default()).unwrap();
        e.select_all();
        e.insert_text("ЖК «Комплекс»");
        let (result, revision) = e.commit_to_file().unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, result.html);
        assert_eq!(revision, sha256_hex(&on_disk));
        assert!(on_disk.contains("<span class=\"nav-btn active\">ЖК «Комплекс»</span>"));
        // Editing continues against the re-based span.
        e.insert_text("!");
        let (again, _) = e.commit_to_file().unwrap();
        assert!(again.html.contains("ЖК «Комплекс»!</span>"));
        let (noop, rev) = e.commit_to_file().unwrap();
        assert!(!noop.changed);
        assert_eq!(rev, sha256_hex(&again.html));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn undo_and_redo_step_through_word_and_delete_edits() {
        let mut e = editor("Привет");
        e.insert_text(" ");
        for ch in ["м", "и", "р"] {
            e.insert_text(ch);
        }
        assert_eq!(e.buffer, "Привет мир");
        e.backspace();
        e.backspace();
        assert_eq!(e.buffer, "Привет м");

        assert!(e.undo());
        assert_eq!(e.buffer, "Привет мир");
        assert!(e.undo());
        assert_eq!(e.buffer, "Привет ");
        assert!(e.undo());
        assert_eq!(e.buffer, "Привет");
        assert!(!e.undo());

        assert!(e.redo());
        assert_eq!(e.buffer, "Привет ");
        assert!(e.redo());
        assert_eq!(e.buffer, "Привет мир");
        assert!(e.redo());
        assert_eq!(e.buffer, "Привет м");
        assert!(!e.redo());
    }
}
