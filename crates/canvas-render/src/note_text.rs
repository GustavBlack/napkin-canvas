//! Where the body text of a note or sticky sits, for typing into it.
//!
//! A note at rest is drawn by [`crate::scene`] with its `@Name` tags as pills. While it is
//! typed into, the body is laid out here instead, as plain wrapped lines that keep every
//! space, so a byte offset in the text maps to one place on the card and back.

use canvas_html::editor::{next_grapheme_boundary, prev_grapheme_boundary};
use canvas_model::types::{Card, CardKind, Point};
use skia_safe::Font;

use crate::scene::{Weight, layout_rich, text_width, ui_font, wrap_plain};

/// Space between a note's edge and its text, in world units.
pub(crate) const NOTE_PAD: f32 = 14.0;
pub(crate) const NOTE_TITLE_SIZE: f32 = 15.0;
pub(crate) const NOTE_TEXT_SIZE: f32 = 14.0;
/// Line height as a multiple of the font size.
pub(crate) const NOTE_LINE: f32 = 1.38;
/// Gap under the title.
pub(crate) const NOTE_TITLE_GAP: f32 = 4.0;
/// Room under the text for the footer (who touched the note last, and its code).
const NOTE_FOOTER: f32 = 26.0;

/// The type size of a text card: it is exactly as tall as its lines, so its height says how
/// big they are. `text` must be what the card's height was fitted to.
pub fn text_card_font_size(card: &Card, text: &str) -> f32 {
    let rows = text.split('\n').count().max(1) as f32;
    (card.h as f32 / (rows * NOTE_LINE)).max(1.0)
}

/// The width and height of a text card holding `text` set at `size`.
pub fn text_card_fit(text: &str, size: f32) -> (f64, f64) {
    let font = ui_font(size, Weight::Regular);
    let widest = text
        .split('\n')
        .map(|line| text_width(&font, line))
        .fold(0.0_f32, f32::max);
    let rows = text.split('\n').count().max(1) as f32;
    (
        f64::from(widest.max(size * 0.4)).ceil(),
        f64::from(rows * size * NOTE_LINE),
    )
}

/// The text of the note being typed into, as the scene should show it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoteEdit<'a> {
    pub card_id: &'a str,
    /// The body text, with any input-method composition spliced in.
    pub text: &'a str,
    /// Byte offset of the caret in `text`.
    pub caret: usize,
    /// Selected byte range, if any.
    pub selection: Option<(usize, usize)>,
    /// Byte range still being composed by the input method.
    pub composing: Option<(usize, usize)>,
}

/// The wrapped lines of a note's body and where they sit on the board.
pub struct NoteTextLayout {
    pub(crate) font: Font,
    text: String,
    /// Byte ranges of the wrapped lines; together they cover the whole text.
    pub(crate) lines: Vec<(usize, usize)>,
    /// World position of the first line's top-left corner.
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) line_h: f32,
}

impl NoteTextLayout {
    /// Lays out `text` as the body of `card`: for a note or sticky, wrapped inside it below
    /// its title; for a text card, unwrapped lines that fill it.
    pub fn new(card: &Card, text: &str) -> Self {
        if card.kind == CardKind::Text {
            let size = text_card_font_size(card, text);
            let font = ui_font(size, Weight::Regular);
            return Self {
                lines: wrap_plain(text, &font, f32::INFINITY),
                font,
                text: text.to_string(),
                left: card.x as f32,
                top: card.y as f32,
                line_h: size * NOTE_LINE,
            };
        }
        let inner_w = (card.w as f32 - NOTE_PAD * 2.0).max(1.0);
        let mut top = card.y as f32 + NOTE_PAD;
        if let Some(title) = card.title.as_deref().filter(|t| !t.trim().is_empty()) {
            let font = ui_font(NOTE_TITLE_SIZE, Weight::Bold);
            let rows = layout_rich(title, &font, inner_w).len();
            top += rows as f32 * NOTE_TITLE_SIZE * NOTE_LINE + NOTE_TITLE_GAP;
        }
        let font = ui_font(NOTE_TEXT_SIZE, Weight::Regular);
        Self {
            lines: wrap_plain(text, &font, inner_w),
            font,
            text: text.to_string(),
            left: card.x as f32 + NOTE_PAD,
            top,
            line_h: NOTE_TEXT_SIZE * NOTE_LINE,
        }
    }

    /// The line the caret at `offset` is drawn on. At a soft wrap the offset belongs to both
    /// lines; the caret goes to the start of the lower one.
    pub(crate) fn line_of(&self, offset: usize) -> usize {
        let mut best = 0;
        for (i, &(start, end)) in self.lines.iter().enumerate() {
            if offset >= start && offset <= end {
                best = i;
                let wraps_here = offset == end && self.lines.get(i + 1).is_some_and(|n| n.0 == end);
                if !wraps_here {
                    return i;
                }
            }
        }
        best
    }

    /// World x of `offset` on line `line`.
    pub(crate) fn x_at(&self, line: usize, offset: usize) -> f32 {
        let (start, end) = self.lines[line];
        let offset = offset.clamp(start, end);
        self.left + text_width(&self.font, &self.text[start..offset])
    }

    /// The offset on `line` nearest to world `x`.
    fn offset_on(&self, line: usize, x: f32) -> usize {
        let (start, mut end) = self.lines[line];
        // The space a line wraps at ends it; past it the caret would show on the next line.
        if self.lines.get(line + 1).is_some_and(|n| n.0 == end) && end > start {
            end = prev_grapheme_boundary(&self.text, end).max(start);
        }
        let mut best = (start, f32::INFINITY);
        let mut at = start;
        loop {
            let d = (self.left + text_width(&self.font, &self.text[start..at]) - x).abs();
            if d < best.1 {
                best = (at, d);
            }
            if at >= end {
                return best.0;
            }
            at = next_grapheme_boundary(&self.text, at).min(end);
        }
    }

    /// The text offset nearest to a world point (a click).
    pub fn offset_at(&self, world: Point) -> usize {
        let row = ((world.y as f32 - self.top) / self.line_h).floor();
        let line = (row.max(0.0) as usize).min(self.lines.len().saturating_sub(1));
        self.offset_on(line, world.x as f32)
    }

    /// The offset `rows` lines below `offset` (above when negative), keeping the caret's x.
    /// Moving up from the first line goes to the start, down from the last to the end.
    pub fn offset_rows_from(&self, offset: usize, rows: i32) -> usize {
        let line = self.line_of(offset) as i64 + i64::from(rows);
        if line < 0 {
            return 0;
        }
        if line >= self.lines.len() as i64 {
            return self.text.len();
        }
        self.offset_on(line as usize, self.x_at(self.line_of(offset), offset))
    }

    /// The smallest card height that shows every line, with room for the footer.
    pub fn fitted_height(&self, card: &Card) -> f64 {
        let bottom = self.top + self.lines.len() as f32 * self.line_h;
        f64::from(bottom - card.y as f32 + NOTE_FOOTER).ceil()
    }

    /// The caret's box at `offset`: world x, top and height.
    pub fn caret_box(&self, offset: usize) -> (f32, f32, f32) {
        let line = self.line_of(offset);
        (
            self.x_at(line, offset),
            self.top + line as f32 * self.line_h,
            self.line_h,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvas_model::types::{CardKind, Rect};

    fn note(w: f64) -> Card {
        Card::new(CardKind::Note, Rect::new(100.0, 200.0, w, 160.0))
    }

    #[test]
    fn a_click_lands_on_the_nearest_character_of_the_clicked_line() {
        let card = note(240.0);
        let layout = NoteTextLayout::new(&card, "one\ntwo three");
        assert_eq!(layout.lines, vec![(0, 3), (4, 13)]);
        let left = f64::from(layout.left);
        let (top, line_h) = (f64::from(layout.top), f64::from(layout.line_h));
        assert_eq!(layout.offset_at(Point::new(left - 50.0, top + 2.0)), 0);
        assert_eq!(layout.offset_at(Point::new(left + 900.0, top + 2.0)), 3);
        assert_eq!(
            layout.offset_at(Point::new(left - 50.0, top + line_h + 2.0)),
            4
        );
        assert_eq!(
            layout.offset_at(Point::new(left + 900.0, top + line_h * 9.0)),
            13
        );
        // Just right of the "t" of "two".
        let t = f64::from(text_width(&layout.font, "t"));
        assert_eq!(
            layout.offset_at(Point::new(left + t + 0.5, top + line_h + 2.0)),
            5
        );
    }

    #[test]
    fn up_and_down_keep_the_column_and_stop_at_the_ends() {
        let card = note(240.0);
        let layout = NoteTextLayout::new(&card, "abcdef\nabc\nabcdef");
        assert_eq!(layout.offset_rows_from(2, 1), 9);
        assert_eq!(layout.offset_rows_from(9, 1), 13);
        assert_eq!(layout.offset_rows_from(9, -1), 2);
        assert_eq!(layout.offset_rows_from(2, -1), 0);
        assert_eq!(layout.offset_rows_from(13, 1), 17);
    }

    #[test]
    fn long_text_wraps_and_asks_for_a_taller_card() {
        let card = note(240.0);
        let short = NoteTextLayout::new(&card, "hi");
        let long = NoteTextLayout::new(&card, &"word ".repeat(80));
        assert!(long.lines.len() > 8);
        assert!(short.fitted_height(&card) < card.h);
        assert!(long.fitted_height(&card) > card.h);
        // A caret at a soft wrap is drawn at the start of the lower line.
        let wrap = long.lines[0].1;
        assert_eq!(long.line_of(wrap), 1);
        assert_eq!(long.caret_box(wrap).0, long.left);
    }

    #[test]
    fn a_text_card_is_as_tall_as_its_lines_and_resizing_it_scales_the_type() {
        let (w, h) = text_card_fit("Launch plan\nQ3", 20.0);
        let mut card = Card::new(CardKind::Text, Rect::new(0.0, 0.0, w, h));
        assert!((text_card_font_size(&card, "Launch plan\nQ3") - 20.0).abs() < 1e-3);
        let layout = NoteTextLayout::new(&card, "Launch plan\nQ3");
        assert_eq!(layout.lines, vec![(0, 11), (12, 14)]);
        assert!(
            (layout.x_at(0, 11) - w as f32).abs() <= 1.0,
            "the card hugs its text"
        );
        // Twice the height is twice the type.
        card.h *= 2.0;
        assert!((text_card_font_size(&card, "Launch plan\nQ3") - 40.0).abs() < 1e-3);
        // An empty text card still has one line to put the caret on.
        let (w, h) = text_card_fit("", 20.0);
        assert!(w > 0.0 && (h - 27.6).abs() < 1e-3);
    }

    #[test]
    fn a_title_pushes_the_body_down() {
        let mut card = note(240.0);
        let plain = NoteTextLayout::new(&card, "body").top;
        card.title = Some("Title".into());
        assert!(NoteTextLayout::new(&card, "body").top > plain + NOTE_TITLE_SIZE);
    }
}
