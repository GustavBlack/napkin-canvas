//! Non-overlapping card placement, `beside` positioning and sheet codes.

use crate::types::{Board, Card, CardKind, Point, Rect};

/// Size of a card that does not say its own.
pub const DEFAULT_CARD_SIZE: (f64, f64) = (260.0, 170.0);
/// Clear space kept around every placed card.
pub const MARGIN: f64 = 20.0;
/// Where free placement starts on an empty board.
pub const ORIGIN: f64 = 40.0;
/// Free placement wraps to a new row before a card would cross this x.
pub const ROW_LIMIT: f64 = 1600.0;
/// Linked cards sit far enough apart for the arrow between them to read.
pub const LINKED_GAP: f64 = 96.0;
/// Width an artboard card is drawn at on the board (its height follows the viewport).
pub const ARTBOARD_CARD_WIDTH: f64 = 480.0;

/// Whether a card holds its space; ink, shapes and areas float over the board.
fn blocks(card: &Card) -> bool {
    !card.kind.is_floating()
}

/// Whether a box at `(x, y, w, h)` comes within `MARGIN` of the card.
fn clashes(card: &Card, x: f64, y: f64, w: f64, h: f64) -> bool {
    x < card.x + card.w + MARGIN
        && x + w + MARGIN > card.x
        && y < card.y + card.h + MARGIN
        && y + h + MARGIN > card.y
}

fn first_hit(board: &Board, x: f64, y: f64, w: f64, h: f64) -> Option<&Card> {
    board
        .cards
        .iter()
        .find(|card| blocks(card) && clashes(card, x, y, w, h))
}

/// Where a box asked for at `desired` actually goes: at `desired` when that is clear of every
/// non-floating card by `MARGIN`, otherwise slid straight down past whatever is in the way.
pub fn placement(board: &Board, desired: Rect) -> Point {
    let (x, w, h) = (desired.x, desired.w, desired.h);
    let mut y = desired.y;
    // Each card can push the box down at most once, so this always ends.
    for _ in 0..=board.cards.len() {
        match first_hit(board, x, y, w, h) {
            None => break,
            Some(hit) => y = hit.y + hit.h + 40.0,
        }
    }
    Point::new(x, y)
}

/// Where a box of `size` goes when nobody said where: the first free slot reading the board
/// left to right from the top-left, wrapping into a new row before `ROW_LIMIT`.
pub fn auto_placement(board: &Board, size: (f64, f64)) -> Point {
    let (w, h) = size;
    let (mut x, mut y) = (ORIGIN, ORIGIN);
    let n = board.cards.len();
    // At most `n` hits per row and every wrap leaves one card above for good.
    for _ in 0..(n + 1) * (n + 1) + 1 {
        let Some(hit) = first_hit(board, x, y, w, h) else {
            return Point::new(x, y);
        };
        x = hit.x + hit.w + 60.0;
        if x + w > ROW_LIMIT {
            x = ORIGIN;
            y = (y + h + 60.0).max(hit.y + hit.h + 60.0);
        }
    }
    placement(board, Rect::new(ORIGIN, y, w, h))
}

/// Cards already wired from `source` that sit to its right.
fn follows<'a>(board: &'a Board, source: &Card) -> Vec<&'a Card> {
    let edge = source.x + source.w;
    board
        .edges
        .iter()
        .filter(|e| e.from == source.id)
        .filter_map(|e| board.card(&e.to))
        .filter(|card| card.x > edge)
        .collect()
}

/// Where a card following `source` is aimed before sliding clear: in the column right of it,
/// under whatever already follows it there, or level with `source` when nothing does yet.
fn beside_anchor(board: &Board, source: &Card) -> Point {
    let after = follows(board, source);
    if after.is_empty() {
        return Point::new(source.x + source.w + LINKED_GAP, source.y);
    }
    let x = after
        .iter()
        .map(|card| card.x)
        .fold(f64::INFINITY, f64::min);
    let y = after
        .iter()
        .map(|card| card.y + card.h)
        .fold(f64::NEG_INFINITY, f64::max)
        + 40.0;
    Point::new(x, y)
}

/// Where a card of `size` that answers or follows `source` goes: in the column right of it,
/// under whatever already follows it there (or level with `source` when nothing does yet),
/// slid down clear of any other card.
pub fn beside(board: &Board, source: &Card, size: (f64, f64)) -> Point {
    let at = beside_anchor(board, source);
    placement(board, Rect::new(at.x, at.y, size.0, size.1))
}

/// Where a card of `size` about one `part` of `host` goes (a note pinned to an element of an
/// artboard): the free place nearest that part among those right of, under and left of `host`,
/// level with the part, or else above it. `None` when all four are taken.
pub fn near_part(board: &Board, host: &Card, part: Rect, size: (f64, f64)) -> Option<Point> {
    const GAP: f64 = 40.0;
    // Above a card is its title, which the gap has to clear as well.
    const TITLE: f64 = 24.0;
    let (w, h) = size;
    let x = part.x.clamp(host.x, (host.x + host.w - w).max(host.x));
    let y = part.y.clamp(host.y, (host.y + host.h - h).max(host.y));
    let about = part.center();
    let away = |at: &Point| {
        let (dx, dy) = (at.x + w / 2.0 - about.x, at.y + h / 2.0 - about.y);
        dx * dx + dy * dy
    };
    let free = |at: &Point| first_hit(board, at.x, at.y, w, h).is_none();
    [
        Point::new(host.x + host.w + GAP, y),
        Point::new(x, host.y + host.h + GAP),
        Point::new(host.x - GAP - w, y),
    ]
    .into_iter()
    .filter(free)
    .min_by(|a, b| away(a).total_cmp(&away(b)))
    // Over the card only when nothing else is free: a note reads after what it is about.
    .or_else(|| Some(Point::new(x, host.y - GAP - TITLE - h)).filter(free))
}

/// [`beside`], but when the column under `source`'s followers is blocked by a card further
/// down, first shifts everything from that card down so the new one fits right under the last
/// follower. Returns `None` when `source_id` is not on the board.
pub fn make_room_beside(board: &mut Board, source_id: &str, size: (f64, f64)) -> Option<Point> {
    let source = board.card(source_id)?;
    let at = beside_anchor(board, source);
    if !follows(board, source).is_empty() {
        let top = board
            .cards
            .iter()
            .filter(|card| blocks(card) && clashes(card, at.x, at.y, size.0, size.1))
            .map(|card| card.y)
            .fold(f64::INFINITY, f64::min);
        if top.is_finite() && top >= at.y - 40.0 {
            let shift = at.y + size.1 + 40.0 - top;
            for card in &mut board.cards {
                if card.y >= top {
                    card.y += shift;
                }
            }
        }
    }
    let source = board.card(source_id)?;
    Some(beside(board, source, size))
}

/// The number of the next sheet: one more than the highest number any card code starts with.
pub fn next_sheet_number(board: &Board) -> u32 {
    board
        .cards
        .iter()
        .filter_map(|card| card.code.as_deref())
        .map(|code| {
            let digits: String = code.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

/// The code on the face of the `index`-th card of sheet `number`: `1A`, `1B`, … `1Z`, `1AA`.
pub fn sheet_code(number: u32, index: usize) -> String {
    let mut letters = Vec::new();
    let mut n = index + 1;
    while n > 0 {
        n -= 1;
        letters.push(char::from(b'A' + (n % 26) as u8));
        n /= 26;
    }
    letters.reverse();
    format!("{number}{}", letters.into_iter().collect::<String>())
}

/// The on-board size of an artboard card for a design viewport: `ARTBOARD_CARD_WIDTH` wide,
/// scaled down further for tall viewports so it is never more than 9/8 of that high.
pub fn artboard_frame(viewport: [u32; 2]) -> (f64, f64) {
    let vw = f64::from(viewport[0].max(1));
    let vh = f64::from(viewport[1].max(1));
    let scale = (ARTBOARD_CARD_WIDTH / vw).min(ARTBOARD_CARD_WIDTH * 9.0 / 8.0 / vh);
    ((vw * scale).round(), (vh * scale).round())
}

/// Where one more artboard of `size` goes on a board that already has some: at the end of
/// their last row while that has fewer than `cols` in it and the place is free, otherwise at
/// the start of a new row under all of them. Files an agent writes one at a time therefore
/// fill rows, as a folder opened all at once does, whatever their sizes.
pub fn artboard_row_position(board: &Board, size: (f64, f64), cols: usize, gap: f64) -> Point {
    let (w, h) = size;
    let artboards = || board.cards.iter().filter(|c| c.kind == CardKind::Artboard);
    let Some(top) = artboards().map(|c| c.y).reduce(f64::max) else {
        return placement(board, Rect::new(ORIGIN, ORIGIN, w, h));
    };
    // The last row: every artboard whose top is level with the lowest one's.
    let row = || artboards().filter(|c| (c.y - top).abs() < 1.0);
    let end = row().map(|c| c.x + c.w).fold(f64::NEG_INFINITY, f64::max) + gap;
    if row().count() < cols.max(1) && first_hit(board, end, top, w, h).is_none() {
        return Point::new(end, top);
    }
    let left = artboards().map(|c| c.x).fold(f64::INFINITY, f64::min);
    let under = artboards()
        .map(|c| c.y + c.h)
        .fold(f64::NEG_INFINITY, f64::max);
    placement(board, Rect::new(left, under + gap, w, h))
}

/// Top-left corners for `count` cards of `w`×`h` laid out `cols` across with `gap` between,
/// as one block clear of everything already on the board.
pub fn artboard_grid_positions(
    board: &Board,
    count: usize,
    w: f64,
    h: f64,
    cols: usize,
    gap: f64,
) -> Vec<Point> {
    if count == 0 {
        return Vec::new();
    }
    let cols = cols.max(1);
    let across = cols.min(count);
    let rows = count.div_ceil(cols);
    let block = Rect::new(
        ORIGIN,
        ORIGIN,
        across as f64 * (w + gap) - gap,
        rows as f64 * (h + gap) - gap,
    );
    let origin = placement(board, block);
    (0..count)
        .map(|i| {
            Point::new(
                origin.x + (i % cols) as f64 * (w + gap),
                origin.y + (i / cols) as f64 * (h + gap),
            )
        })
        .collect()
}
