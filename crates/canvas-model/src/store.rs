//! Board operations and atomic `board.json` persistence.
//!
//! Every operation exists twice: as an in-memory method on [`Board`] (for the native UI, which
//! applies edits locally with undo/redo), and as a [`Store`] method that loads the project's
//! board, applies the same operation, and saves atomically only when something changed.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::geometry::areas;
use crate::mentions;
use crate::placement::{
    DEFAULT_CARD_SIZE, LINKED_GAP, ORIGIN, artboard_frame, artboard_grid_positions,
    artboard_row_position, auto_placement, make_room_beside, near_part, next_sheet_number,
    placement, sheet_code,
};
use crate::types::{
    ArtboardEntry, Board, Card, CardAddInput, CardKind, CardUpdate, DrawInput, DrawItem,
    DrawResult, Edge, Mention, ModelError, Point, Rect,
};

/// Room between the edge of an area and what an agent puts in it.
pub const AREA_INSET: f64 = 32.0;
/// Room above an area's box for the tab that carries its name.
pub const AREA_TAB: f64 = 34.0;
/// Artboards synced from disk are laid out this many across.
pub const ARTBOARD_COLUMNS: usize = 4;
/// Space between synced artboards (room for each card's title header).
pub const ARTBOARD_GAP: f64 = 64.0;

/// A project or file name made only of ASCII letters, digits, `_` and `-`.
pub fn safe_name(name: &str) -> Result<String, ModelError> {
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(name.to_string())
    } else {
        Err(ModelError::InvalidName(name.to_string()))
    }
}

/// Index of the card named the way people and agents name it: by id, by the code on its
/// face (any case), or, for an artboard, by its file (`02-landing.html`, `deck/02-landing.html`
/// or the whole path) when only one artboard on the board is that file.
pub(crate) fn card_index(board: &Board, id_or_code: &str) -> Result<usize, ModelError> {
    board
        .cards
        .iter()
        .position(|card| card.id == id_or_code)
        .or_else(|| {
            board.cards.iter().position(|card| {
                card.code
                    .as_deref()
                    .is_some_and(|code| code.eq_ignore_ascii_case(id_or_code))
            })
        })
        .or_else(|| artboard_index_by_file(board, id_or_code))
        .ok_or_else(|| card_not_found(board, id_or_code))
}

/// The one artboard whose file path ends with `file`, compared a whole path component at a
/// time, so `landing.html` does not name `02-landing.html`.
fn artboard_index_by_file(board: &Board, file: &str) -> Option<usize> {
    let file = std::path::Path::new(file.trim());
    file.file_name()?;
    let mut matches = board.cards.iter().enumerate().filter(|(_, card)| {
        card.html_path
            .as_deref()
            .is_some_and(|path| std::path::Path::new(path).ends_with(file))
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// The error for a name no card answers to, with the names that would have worked.
pub(crate) fn card_not_found(board: &Board, name: &str) -> ModelError {
    const SHOWN: usize = 24;
    let named: Vec<String> = board
        .cards
        .iter()
        .filter_map(|card| {
            let code = card.code.as_deref()?;
            let file = card
                .html_path
                .as_deref()
                .and_then(|path| std::path::Path::new(path).file_name())
                .map(|file| format!(" ({})", file.to_string_lossy()));
            Some(format!("{code}{}", file.unwrap_or_default()))
        })
        .collect();
    let known = match named.len() {
        0 => "It has no cards with a code yet.".to_owned(),
        n if n > SHOWN => format!(
            "Cards here: {} and {} more.",
            named[..SHOWN].join(", "),
            n - SHOWN
        ),
        _ => format!("Cards here: {}.", named.join(", ")),
    };
    ModelError::CardNotFound {
        name: name.to_owned(),
        known,
    }
}

/// The card with this id, with this code on its face (any case), or showing this file.
pub fn find_card<'a>(board: &'a Board, id_or_code: &str) -> Result<&'a Card, ModelError> {
    card_index(board, id_or_code).map(|index| &board.cards[index])
}

/// The area with this id, or with this name (trimmed, any case).
pub fn find_area<'a>(board: &'a Board, id_or_name: &str) -> Result<&'a Card, ModelError> {
    let all = || {
        board
            .cards
            .iter()
            .filter(|card| card.kind == CardKind::Area)
    };
    let wanted = id_or_name.trim().to_lowercase();
    all()
        .find(|card| card.id == id_or_name)
        .or_else(|| {
            all().find(|card| {
                card.title
                    .as_deref()
                    .is_some_and(|title| title.trim().to_lowercase() == wanted)
            })
        })
        .ok_or_else(|| {
            let names: Vec<&str> = all().filter_map(|card| card.title.as_deref()).collect();
            ModelError::AreaNotFound {
                name: id_or_name.to_string(),
                known: if names.is_empty() {
                    "It has no areas yet".to_string()
                } else {
                    format!("Its areas: {}", names.join(", "))
                },
            }
        })
}

fn kind_name(kind: CardKind) -> &'static str {
    match kind {
        CardKind::Artboard => "artboard",
        CardKind::Image => "image",
        CardKind::Note => "note",
        CardKind::Idea => "idea",
        CardKind::Shape => "shape",
        CardKind::Ink => "drawing",
        CardKind::Text => "text",
        CardKind::Area => "area",
    }
}

/// Whether an arrow may join `from` and `to` (both ids of cards on the board).
fn check_link(board: &Board, from: &str, to: &str) -> Result<(), ModelError> {
    if from == to {
        return Err(ModelError::SelfLoop);
    }
    for id in [from, to] {
        let card = board.card(id).ok_or_else(|| card_not_found(board, id))?;
        check_endpoint(card)?;
    }
    Ok(())
}

fn check_endpoint(card: &Card) -> Result<(), ModelError> {
    match card.kind {
        CardKind::Ink => Err(ModelError::InvalidEdge(
            "Drawings cannot be connected".into(),
        )),
        CardKind::Area => Err(ModelError::InvalidEdge("Areas cannot be connected".into())),
        _ => Ok(()),
    }
}

/// Default size of a new card of `kind` that says none of its own.
fn default_size(input: &CardAddInput) -> (f64, f64) {
    match input.kind {
        CardKind::Artboard => artboard_frame(input.viewport.unwrap_or([1920, 1080])),
        CardKind::Image => (320.0, 240.0),
        CardKind::Area => (640.0, 400.0),
        CardKind::Ink => match input.points.as_deref() {
            Some(points) if points.len() >= 2 => {
                let w = points.iter().step_by(2).fold(1.0f64, |m, &v| m.max(v));
                let h = points
                    .iter()
                    .skip(1)
                    .step_by(2)
                    .fold(1.0f64, |m, &v| m.max(v));
                (w, h)
            }
            _ => DEFAULT_CARD_SIZE,
        },
        // 20 px type: a line is 28 tall and a character about 11 wide. The app refits the
        // width to the real glyphs when the text is next edited.
        CardKind::Text => {
            let text = input.text.as_deref().unwrap_or_default();
            let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
            (
                (longest.max(1) as f64 * 11.0).ceil(),
                text.lines().count().max(1) as f64 * 28.0,
            )
        }
        _ => DEFAULT_CARD_SIZE,
    }
}

fn file_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// In-memory board operations. [`Store`] wraps each in an atomic load → apply → save.
impl Board {
    /// See [`find_card`].
    pub fn find_card(&self, id_or_code: &str) -> Result<&Card, ModelError> {
        find_card(self, id_or_code)
    }

    /// See [`find_area`].
    pub fn find_area(&self, id_or_name: &str) -> Result<&Card, ModelError> {
        find_area(self, id_or_name)
    }

    /// Where a box of `size` goes in the area (id or name): clear of what is already in it.
    /// The area grows to hold the box, and whatever lay beyond an edge that moved shifts out
    /// by as much, so nothing ends up under the grown area.
    pub fn room(&mut self, area: &str, size: (f64, f64)) -> Result<Point, ModelError> {
        let area_id = self.find_area(area)?.id.clone();
        let inside: HashSet<String> = areas(self)
            .into_iter()
            .find(|info| info.id == area_id)
            .map(|info| info.cards.into_iter().collect())
            .unwrap_or_default();
        let held = Board {
            cards: self
                .cards
                .iter()
                .filter(|card| inside.contains(&card.id))
                .cloned()
                .collect(),
            edges: Vec::new(),
            ..Board::default()
        };
        let space = self.card(&area_id).expect("area found above").rect();
        let at = placement(
            &held,
            Rect::new(space.x + AREA_INSET, space.y + AREA_INSET, size.0, size.1),
        );
        let w = (at.x + size.0 + AREA_INSET - space.right()).max(0.0);
        let h = (at.y + size.1 + AREA_INSET - space.bottom()).max(0.0);
        for card in &mut self.cards {
            if card.id == area_id || inside.contains(&card.id) {
                continue;
            }
            let across = card.x < space.right() + w && card.x + card.w > space.x;
            let along = card.y < space.bottom() + h && card.y + card.h > space.y;
            if across && card.y >= space.bottom() {
                card.y += h;
            } else if along && card.x >= space.right() {
                card.x += w;
            }
        }
        let area = self.card_mut(&area_id).expect("area found above");
        area.w += w;
        area.h += h;
        Ok(at)
    }

    /// Adds a card where [`CardAddInput`] says, wired from `after` when given, and returns it.
    pub fn add_card(
        &mut self,
        input: CardAddInput,
        agent: Option<&str>,
    ) -> Result<Card, ModelError> {
        let source = match input.after.as_deref() {
            Some(name) => {
                let source = self.find_card(name)?.clone();
                check_endpoint(&source)?;
                if matches!(input.kind, CardKind::Ink | CardKind::Area) {
                    return Err(ModelError::InvalidEdge(format!(
                        "A new {} cannot follow a card",
                        kind_name(input.kind)
                    )));
                }
                Some(source)
            }
            None => None,
        };
        let size = match &source {
            Some(source) if source.kind == input.kind => (source.w, source.h),
            _ => default_size(&input),
        };
        let (w, h) = (input.w.unwrap_or(size.0), input.h.unwrap_or(size.1));
        let free = input.x.is_none() && input.y.is_none();
        let drawn = (input.exact || input.kind.is_floating()) && !free;
        let at = match (input.in_area.as_deref(), &source, input.x, input.y) {
            (Some(area), None, None, None) => self.room(area, (w, h))?,
            (_, _, Some(x), Some(y)) if drawn => Point::new(x, y),
            (_, Some(source), None, None) => {
                make_room_beside(self, &source.id, (w, h)).expect("source found above")
            }
            (_, _, x, y) if !free => placement(
                self,
                Rect::new(x.unwrap_or(ORIGIN), y.unwrap_or(ORIGIN), w, h),
            ),
            _ => auto_placement(self, (w, h)),
        };
        let mut card = Card::new(input.kind, Rect::new(at.x, at.y, w, h));
        card.title = input.title;
        card.text = input.text;
        card.code = input.code;
        card.group = input.group;
        card.html_path = input.html_path;
        card.viewport = input.viewport;
        card.order = input.order;
        card.image = input.image;
        card.revision = input.revision;
        card.pin = input.pin;
        card.points = input.points;
        card.ink = input.ink;
        card.color = input.color;
        card.figure = input.figure;
        card.fill = input.fill;
        card.updated_by = agent.map(str::to_string);
        if let Some(source) = &source {
            self.edges
                .push(Edge::new(source.id.clone(), card.id.clone()));
        }
        if card.kind == CardKind::Artboard
            && let Some(path) = card.html_path.as_deref()
        {
            self.include_artboard(path);
        }
        self.cards.push(card.clone());
        Ok(card)
    }

    /// Applies every field the patch sets to the card (`patch.id` is an id or code). A new
    /// artboard viewport without a new height keeps the card's width and takes the viewport's
    /// aspect ratio.
    pub fn update_card(
        &mut self,
        patch: CardUpdate,
        agent: Option<&str>,
    ) -> Result<Card, ModelError> {
        let index = card_index(self, &patch.id)?;
        let card = &mut self.cards[index];
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = patch.$field {
                    card.$field = value;
                }
            )*};
        }
        macro_rules! set_opt {
            ($($field:ident),*) => {$(
                if let Some(value) = patch.$field {
                    card.$field = Some(value);
                }
            )*};
        }
        set!(x, y, w, h);
        set_opt!(
            title, text, html_path, viewport, order, image, revision, pin, color, fill, points
        );
        if let Some([vw, vh]) = patch.viewport
            && card.kind == CardKind::Artboard
            && patch.h.is_none()
            && vw > 0
        {
            card.h = (card.w * f64::from(vh) / f64::from(vw)).round();
        }
        if let Some(agent) = agent {
            card.updated_by = Some(agent.to_string());
        }
        let out = card.clone();
        if out.kind == CardKind::Artboard
            && let Some(path) = out.html_path.as_deref()
        {
            self.include_artboard(path);
        }
        Ok(out)
    }

    /// Deletes the cards named in `ids` (ids or codes; unknown names are skipped) that are of
    /// `kind` when given, or every card of `kind` when `ids` is empty, with their arrows.
    /// Returns the deleted ids. With no ids and no kind nothing is deleted.
    pub fn delete_cards(&mut self, ids: &[String], kind: Option<CardKind>) -> Vec<String> {
        if ids.is_empty() && kind.is_none() {
            return Vec::new();
        }
        let named: HashSet<String> = ids
            .iter()
            .filter_map(|name| find_card(self, name).ok())
            .map(|card| card.id.clone())
            .collect();
        let gone: Vec<String> = self
            .cards
            .iter()
            .filter(|card| ids.is_empty() || named.contains(&card.id))
            .filter(|card| kind.is_none_or(|kind| card.kind == kind))
            .map(|card| card.id.clone())
            .collect();
        let set: HashSet<&str> = gone.iter().map(String::as_str).collect();
        let removed_artboards: Vec<String> = self
            .cards
            .iter()
            .filter(|card| set.contains(card.id.as_str()) && card.kind == CardKind::Artboard)
            .filter_map(|card| card.html_path.clone())
            .collect();
        self.cards.retain(|card| !set.contains(card.id.as_str()));
        self.edges
            .retain(|edge| !set.contains(edge.from.as_str()) && !set.contains(edge.to.as_str()));
        for path in removed_artboards {
            let still_present = self.cards.iter().any(|card| {
                card.kind == CardKind::Artboard && card.html_path.as_deref() == Some(path.as_str())
            });
            if !still_present {
                self.exclude_artboard(&path);
            }
        }
        gone
    }

    /// Wires `from` to `to` (ids or codes). Idempotent: an existing arrow between them is
    /// returned as is. Refuses self-loops, drawings and areas.
    pub fn connect(&mut self, from: &str, to: &str) -> Result<Edge, ModelError> {
        let from = self.find_card(from)?.id.clone();
        let to = self.find_card(to)?.id.clone();
        if let Some(edge) = self.edges.iter().find(|e| e.from == from && e.to == to) {
            return Ok(edge.clone());
        }
        check_link(self, &from, &to)?;
        let edge = Edge::new(from, to);
        self.edges.push(edge.clone());
        Ok(edge)
    }

    /// Removes the arrow with this id; `false` when there was none.
    pub fn disconnect(&mut self, edge_id: &str) -> bool {
        let before = self.edges.len();
        self.edges.retain(|edge| edge.id != edge_id);
        self.edges.len() != before
    }

    /// Puts cards and arrows back (undo of a delete, paste, import). Cards already on the board
    /// are kept unless `replace`; arrows in `unlink` are removed first; arrows are added once
    /// both ends exist and only when no arrow joins the same cards. Returns what was restored.
    pub fn restore(
        &mut self,
        cards: Vec<Card>,
        edges: Vec<Edge>,
        replace: bool,
        unlink: &[String],
    ) -> Board {
        let unlinked: HashSet<&str> = unlink.iter().map(String::as_str).collect();
        self.edges
            .retain(|edge| !unlinked.contains(edge.id.as_str()));
        let present: HashSet<String> = self.cards.iter().map(|card| card.id.clone()).collect();
        let mut incoming: Vec<Card> = Vec::new();
        let mut slot: HashMap<String, usize> = HashMap::new();
        for card in cards {
            if !replace && present.contains(&card.id) {
                continue;
            }
            match slot.get(&card.id) {
                Some(&i) => incoming[i] = card,
                None => {
                    slot.insert(card.id.clone(), incoming.len());
                    incoming.push(card);
                }
            }
        }
        for card in &mut self.cards {
            if let Some(&i) = slot.get(&card.id) {
                *card = incoming[i].clone();
            }
        }
        self.cards.extend(
            incoming
                .iter()
                .filter(|card| !present.contains(&card.id))
                .cloned(),
        );
        for card in incoming
            .iter()
            .filter(|card| card.kind == CardKind::Artboard)
        {
            if let Some(path) = card.html_path.as_deref() {
                self.include_artboard(path);
            }
        }
        let mut restored = Vec::new();
        let mut waiting = edges;
        loop {
            let mut placed = false;
            waiting.retain(|edge| {
                let known = self
                    .edges
                    .iter()
                    .any(|e| e.id == edge.id || (e.from == edge.from && e.to == edge.to));
                if known {
                    return false;
                }
                if check_link(self, &edge.from, &edge.to).is_err() {
                    return true;
                }
                self.edges.push(edge.clone());
                restored.push(edge.clone());
                placed = true;
                false
            });
            if !placed {
                break;
            }
        }
        Board {
            cards: incoming,
            edges: restored,
            ..Board::default()
        }
    }

    /// An agent sketch in one call: labelled shapes, notes, and arrows between them (by
    /// `ref`) or to cards already on the board, optionally wrapped in a new named area
    /// (`section`) or drawn into an existing one (`in`).
    pub fn draw_sketch(
        &mut self,
        input: DrawInput,
        agent: Option<&str>,
    ) -> Result<DrawResult, ModelError> {
        if input.section.is_some() && input.in_area.is_some() {
            return Err(ModelError::InvalidInput(
                "Give section to make a new area, or in to draw in one, not both".into(),
            ));
        }
        let mut refs = HashSet::new();
        for item in &input.items {
            let reference = match item {
                DrawItem::Shape { reference, .. } | DrawItem::Note { reference, .. } => reference,
                DrawItem::Arrow { .. } => continue,
            };
            if let Some(name) = reference
                && !refs.insert(name.as_str())
            {
                return Err(ModelError::InvalidInput(format!(
                    "Two items use the ref {name}"
                )));
            }
        }
        for item in &input.items {
            let DrawItem::Arrow { arrow } = item else {
                continue;
            };
            if arrow[0] == arrow[1] {
                return Err(ModelError::SelfLoop);
            }
            for end in arrow {
                if refs.contains(end.as_str()) {
                    continue;
                }
                let card = self.find_card(end)?;
                if matches!(card.kind, CardKind::Area | CardKind::Ink) {
                    return Err(ModelError::InvalidEdge(format!(
                        "An arrow cannot end at {}",
                        if card.kind == CardKind::Area {
                            "an area"
                        } else {
                            "a drawing"
                        }
                    )));
                }
            }
        }
        if let Some(area) = input.in_area.as_deref() {
            self.find_area(area)?;
        }
        let boxes: Vec<Rect> = input
            .items
            .iter()
            .filter_map(|item| match item {
                DrawItem::Shape { x, y, w, h, .. } | DrawItem::Note { x, y, w, h, .. } => {
                    Some(Rect::new(
                        *x,
                        *y,
                        w.unwrap_or(DEFAULT_CARD_SIZE.0),
                        h.unwrap_or(DEFAULT_CARD_SIZE.1),
                    ))
                }
                DrawItem::Arrow { .. } => None,
            })
            .collect();
        let left = boxes.iter().map(|b| b.x).fold(0.0f64, f64::min);
        let top = boxes.iter().map(|b| b.y).fold(0.0f64, f64::min);
        let w = boxes.iter().map(Rect::right).fold(0.0f64, f64::max) - left;
        let h = boxes.iter().map(Rect::bottom).fold(0.0f64, f64::max) - top;
        let (pad, lift) = if input.section.is_some() {
            (AREA_INSET, AREA_TAB)
        } else {
            (0.0, 0.0)
        };
        let origin = if let Some(area) = input.in_area.as_deref() {
            self.room(area, (w, h))?
        } else if input.x.is_some() || input.y.is_some() {
            Point::new(input.x.unwrap_or(ORIGIN), input.y.unwrap_or(ORIGIN))
        } else {
            let at = placement(
                self,
                Rect::new(ORIGIN, ORIGIN, w + pad * 2.0, h + pad * 2.0 + lift),
            );
            Point::new(at.x + pad, at.y + pad + lift)
        };
        let (dx, dy) = (origin.x - left, origin.y - top);
        let mut result = DrawResult::default();
        if let Some(section) = input.section.as_deref()
            && !boxes.is_empty()
        {
            let area = CardAddInput::new(CardKind::Area)
                .titled(section)
                .at(origin.x - pad, origin.y - pad)
                .sized(w + pad * 2.0, h + pad * 2.0)
                .exact();
            result.cards.push(self.add_card(area, agent)?);
        }
        let mut named: HashMap<String, String> = HashMap::new();
        for item in &input.items {
            let (add, reference, x, y) = match item {
                DrawItem::Shape {
                    shape,
                    label,
                    x,
                    y,
                    w,
                    h,
                    color,
                    fill,
                    reference,
                } => {
                    let mut add = CardAddInput::new(CardKind::Shape);
                    add.figure = Some(*shape);
                    add.title = label.clone();
                    add.color = *color;
                    add.fill = *fill;
                    add.w = *w;
                    add.h = *h;
                    (add, reference, *x, *y)
                }
                DrawItem::Note {
                    note,
                    title,
                    x,
                    y,
                    w,
                    h,
                    reference,
                } => {
                    let mut add = CardAddInput::new(CardKind::Note).with_text(note.clone());
                    add.title = title.clone();
                    add.w = *w;
                    add.h = *h;
                    (add, reference, *x, *y)
                }
                DrawItem::Arrow { .. } => continue,
            };
            let card = self.add_card(add.at(x + dx, y + dy).exact(), agent)?;
            if let Some(name) = reference {
                named.insert(name.clone(), card.id.clone());
            }
            result.cards.push(card);
        }
        for item in &input.items {
            let DrawItem::Arrow { arrow: [from, to] } = item else {
                continue;
            };
            let from = named.get(from).cloned().unwrap_or_else(|| from.clone());
            let to = named.get(to).cloned().unwrap_or_else(|| to.clone());
            let edge = self.connect(&from, &to)?;
            if !result.edges.contains(&edge) {
                result.edges.push(edge);
            }
        }
        Ok(result)
    }

    /// Mirrors `.html` files on disk as artboard cards, idempotently. A file that already has
    /// a card keeps its position and width (the person may have arranged it); its viewport,
    /// revision and order follow the entry, and its title is filled only when it has none.
    /// Paths listed in `excluded_artboards` (artboard cards explicitly removed from the board)
    /// are skipped until re-added, repointed, or restored. New included files arrive as one
    /// sheet (codes `NA`, `NB`, …) in a grid clear of everything else. Returns one card per
    /// distinct included entry path, in entry order.
    pub fn sync_artboards(&mut self, entries: &[ArtboardEntry]) -> Vec<Card> {
        let mut seen = HashSet::new();
        let entries: Vec<&ArtboardEntry> = entries
            .iter()
            .filter(|entry| seen.insert(entry.html_path.as_str()))
            .collect();
        let mut ids: Vec<Option<String>> = Vec::with_capacity(entries.len());
        let mut fresh: Vec<(usize, &ArtboardEntry)> = Vec::new();
        for (slot, &entry) in entries.iter().enumerate() {
            let existing = self.cards.iter_mut().find(|card| {
                card.kind == CardKind::Artboard
                    && card.html_path.as_deref() == Some(entry.html_path.as_str())
            });
            let Some(card) = existing else {
                ids.push(None);
                if !self.is_artboard_excluded(&entry.html_path) {
                    fresh.push((slot, entry));
                }
                continue;
            };
            if card.title.is_none() {
                card.title = Some(
                    entry
                        .title
                        .clone()
                        .unwrap_or_else(|| file_stem(&entry.html_path)),
                );
            }
            if let Some(viewport @ [vw, vh]) = entry.viewport
                && card.viewport != Some(viewport)
            {
                card.viewport = Some(viewport);
                if vw > 0 {
                    card.h = (card.w * f64::from(vh) / f64::from(vw)).round();
                }
            }
            if entry.revision.is_some() && card.revision != entry.revision {
                card.revision = entry.revision.clone();
            }
            if entry.order.is_some() && card.order != entry.order {
                card.order = entry.order;
            }
            ids.push(Some(card.id.clone()));
        }
        if !fresh.is_empty() {
            let frames: Vec<(f64, f64)> = fresh
                .iter()
                .map(|(_, entry)| artboard_frame(entry.viewport.unwrap_or([1920, 1080])))
                .collect();
            let cell_w = frames.iter().map(|f| f.0).fold(0.0f64, f64::max);
            let cell_h = frames.iter().map(|f| f.1).fold(0.0f64, f64::max);
            // The first artboards on a board are laid out as one grid. Later ones carry on
            // the rows already there, one at a time.
            let mut grid = if self.cards.iter().any(|c| c.kind == CardKind::Artboard) {
                Vec::new()
            } else {
                artboard_grid_positions(
                    self,
                    fresh.len(),
                    cell_w,
                    cell_h,
                    ARTBOARD_COLUMNS,
                    ARTBOARD_GAP,
                )
            }
            .into_iter();
            let number = next_sheet_number(self);
            let group = (fresh.len() > 1).then(|| uuid::Uuid::new_v4().to_string());
            for (index, ((slot, entry), frame)) in fresh.iter().zip(&frames).enumerate() {
                let spot = grid.next().unwrap_or_else(|| {
                    artboard_row_position(self, *frame, ARTBOARD_COLUMNS, ARTBOARD_GAP)
                });
                let mut card = Card::new(
                    CardKind::Artboard,
                    Rect::new(spot.x, spot.y, frame.0, frame.1),
                );
                card.title = Some(
                    entry
                        .title
                        .clone()
                        .unwrap_or_else(|| file_stem(&entry.html_path)),
                );
                card.html_path = Some(entry.html_path.clone());
                card.viewport = entry.viewport;
                card.revision = entry.revision.clone();
                card.order = entry.order;
                card.code = Some(sheet_code(number, index));
                card.group = group.clone();
                ids[*slot] = Some(card.id.clone());
                self.cards.push(card);
            }
        }
        ids.into_iter()
            .flatten()
            .filter_map(|id| self.card(&id).cloned())
            .collect()
    }
}

type Listener = Box<dyn Fn(&str, &Board) + Send + Sync>;

fn io_at(path: &Path, source: std::io::Error) -> ModelError {
    ModelError::IoAt {
        path: path.to_path_buf(),
        source,
    }
}

/// True when saving `after` over `before` drops enough cards to be worth a snapshot.
fn loses_many_cards(before: &Board, after: &Board) -> bool {
    let kept: HashSet<&str> = after.cards.iter().map(|card| card.id.as_str()).collect();
    let lost = before
        .cards
        .iter()
        .filter(|card| !kept.contains(card.id.as_str()))
        .count();
    lost >= SNAPSHOT_AFTER_LOSING || (lost > 0 && after.cards.is_empty())
}

/// Keeps the current `board.json` under `backups/` before it is replaced. Best effort: a
/// snapshot that cannot be made never stops the save.
fn keep_snapshot(dir: &Path, file: &Path) {
    let backups = dir.join("backups");
    if !file.is_file() || fs::create_dir_all(&backups).is_err() {
        return;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let mut target = backups.join(format!("board-{stamp:013}.json"));
    let mut again = 1;
    while target.exists() {
        target = backups.join(format!("board-{stamp:013}-{again}.json"));
        again += 1;
    }
    if fs::hard_link(file, &target).is_err() && fs::copy(file, &target).is_err() {
        return;
    }
    let files = snapshot_files(&backups);
    for old in files
        .iter()
        .take(files.len().saturating_sub(SNAPSHOTS_KEPT))
    {
        let _ = fs::remove_file(old);
    }
}

fn snapshot_files(backups: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(backups)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("board-") && name.ends_with(".json"))
        })
        .collect();
    files.sort();
    files
}

/// A save that removes at least this many cards keeps the board it replaces as a snapshot.
pub const SNAPSHOT_AFTER_LOSING: usize = 3;
/// How many snapshots each project keeps; the oldest go first.
pub const SNAPSHOTS_KEPT: usize = 20;

/// Projects on disk: `<root>/projects/<project>/board.json` plus a `media/` folder.
///
/// Writes are atomic (a uniquely named `.tmp` file, flushed, then renamed over `board.json`)
/// and every read-modify-write operation holds one in-process lock and an advisory file lock
/// (`<root>/locks/<project>.lock`), so parallel requests from many agents, and from a second
/// process opened on the same data folder, never lose each other's edits.
///
/// A save that removes [`SNAPSHOT_AFTER_LOSING`] cards or more, or the last card, first keeps
/// the board it replaces in `<project>/backups/board-<unix ms>.json`, so a mass delete nobody
/// meant can be put back (`board.restore` takes the cards and edges from that file).
pub struct Store {
    root: PathBuf,
    lock: Mutex<()>,
    listener: Option<Listener>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("root", &self.root)
            .field("listener", &self.listener.is_some())
            .finish()
    }
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            lock: Mutex::new(()),
            listener: None,
        }
    }

    /// Calls `listener(project, board)` after every save (e.g. to broadcast over SSE).
    pub fn on_change(mut self, listener: impl Fn(&str, &Board) + Send + Sync + 'static) -> Self {
        self.listener = Some(Box::new(listener));
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>/projects/<project>`.
    pub fn project_dir(&self, project: &str) -> Result<PathBuf, ModelError> {
        Ok(self.root.join("projects").join(safe_name(project)?))
    }

    /// `<root>/projects/<project>/board.json`.
    pub fn board_path(&self, project: &str) -> Result<PathBuf, ModelError> {
        Ok(self.project_dir(project)?.join("board.json"))
    }

    /// `<root>/projects/<project>/media`, created when missing.
    pub fn media_dir(&self, project: &str) -> Result<PathBuf, ModelError> {
        let dir = self.project_dir(project)?.join("media");
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// The project's board; an empty board when it has never been saved.
    pub fn get(&self, project: &str) -> Result<Board, ModelError> {
        let file = self.board_path(project)?;
        match fs::read_to_string(&file) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Board::default()),
            Err(error) => Err(io_at(&file, error)),
        }
    }

    /// Atomically replaces the project's `board.json`.
    pub fn save(&self, project: &str, board: &Board) -> Result<(), ModelError> {
        let _guard = self.guard();
        let _file_lock = self.file_lock(project);
        let before = self.get(project).ok();
        self.write(project, board, before.as_ref())
    }

    /// The snapshots kept for the project, oldest first. See [`Store`].
    pub fn snapshots(&self, project: &str) -> Result<Vec<PathBuf>, ModelError> {
        Ok(snapshot_files(&self.project_dir(project)?.join("backups")))
    }

    /// Holds other processes that share this data folder out of a read-modify-write cycle.
    /// Best effort: a folder where the lock file cannot be made is used without one.
    fn file_lock(&self, project: &str) -> Option<fs::File> {
        let name = safe_name(project).ok()?;
        let dir = self.root.join("locks");
        fs::create_dir_all(&dir).ok()?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{name}.lock")))
            .ok()?;
        file.lock().ok()?;
        Some(file)
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(
        &self,
        project: &str,
        board: &Board,
        before: Option<&Board>,
    ) -> Result<(), ModelError> {
        let dir = self.project_dir(project)?;
        fs::create_dir_all(&dir).map_err(|error| io_at(&dir, error))?;
        let file = dir.join("board.json");
        if before.is_some_and(|before| loses_many_cards(before, board)) {
            keep_snapshot(&dir, &file);
        }
        let tmp = dir.join(format!("board.json.{}.tmp", uuid::Uuid::new_v4().simple()));
        let written = (|| -> Result<(), ModelError> {
            let mut out = fs::File::create(&tmp).map_err(|error| io_at(&tmp, error))?;
            serde_json::to_writer_pretty(&mut out, board)?;
            out.write_all(b"\n")
                .and_then(|()| out.sync_all())
                .map_err(|error| io_at(&tmp, error))?;
            fs::rename(&tmp, &file).map_err(|error| io_at(&file, error))?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written?;
        if let Some(listener) = &self.listener {
            listener(project, board);
        }
        Ok(())
    }

    /// Loads the board, applies `change` under the store lock, and saves only when the board
    /// actually changed. A failed change leaves `board.json` untouched.
    pub fn transact<T>(
        &self,
        project: &str,
        change: impl FnOnce(&mut Board) -> Result<T, ModelError>,
    ) -> Result<T, ModelError> {
        let _guard = self.guard();
        let _file_lock = self.file_lock(project);
        let before = self.get(project)?;
        let mut board = before.clone();
        let out = change(&mut board)?;
        if board != before {
            self.write(project, &board, Some(&before))?;
        }
        Ok(out)
    }

    /// See [`Board::room`].
    pub fn room(
        &self,
        project: &str,
        area_name: &str,
        size: (f64, f64),
    ) -> Result<Point, ModelError> {
        self.transact(project, |board| board.room(area_name, size))
    }

    /// See [`Board::add_card`].
    pub fn add_card(
        &self,
        project: &str,
        input: CardAddInput,
        agent: Option<&str>,
    ) -> Result<Card, ModelError> {
        self.transact(project, |board| board.add_card(input, agent))
    }

    /// See [`Board::update_card`].
    pub fn update_card(
        &self,
        project: &str,
        patch: CardUpdate,
        agent: Option<&str>,
    ) -> Result<Card, ModelError> {
        self.transact(project, |board| board.update_card(patch, agent))
    }

    /// See [`Board::delete_cards`].
    pub fn delete_cards(
        &self,
        project: &str,
        ids: &[String],
        kind: Option<CardKind>,
    ) -> Result<Vec<String>, ModelError> {
        self.transact(project, |board| Ok(board.delete_cards(ids, kind)))
    }

    /// See [`Board::connect`].
    pub fn connect(
        &self,
        project: &str,
        from_id_or_code: &str,
        to_id_or_code: &str,
    ) -> Result<Edge, ModelError> {
        self.transact(project, |board| {
            board.connect(from_id_or_code, to_id_or_code)
        })
    }

    /// See [`Board::disconnect`].
    pub fn disconnect(&self, project: &str, edge_id: &str) -> Result<bool, ModelError> {
        self.transact(project, |board| Ok(board.disconnect(edge_id)))
    }

    /// See [`Board::restore`]; returns what was restored.
    pub fn restore(
        &self,
        project: &str,
        cards: Vec<Card>,
        edges: Vec<Edge>,
        replace: bool,
        unlink: &[String],
    ) -> Result<Board, ModelError> {
        self.transact(project, |board| {
            Ok(board.restore(cards, edges, replace, unlink))
        })
    }

    /// See [`Board::draw_sketch`].
    pub fn draw_sketch(
        &self,
        project: &str,
        input: DrawInput,
        agent: Option<&str>,
    ) -> Result<DrawResult, ModelError> {
        self.transact(project, |board| board.draw_sketch(input, agent))
    }

    /// See [`Board::sync_artboards`]. Saves only when something changed.
    pub fn sync_artboards(
        &self,
        project: &str,
        entries: &[ArtboardEntry],
    ) -> Result<Vec<Card>, ModelError> {
        self.transact(project, |board| Ok(board.sync_artboards(entries)))
    }

    /// See [`mentions::extract_mentions`].
    pub fn mentions(
        &self,
        project: &str,
        agent: Option<&str>,
        include_done: bool,
    ) -> Result<Vec<Mention>, ModelError> {
        Ok(mentions::extract_mentions(
            &self.get(project)?,
            agent,
            include_done,
        ))
    }

    /// See [`mentions::claim_open_mentions`].
    pub fn claim_mentions(&self, project: &str, agent: &str) -> Result<Vec<Mention>, ModelError> {
        self.transact(project, |board| {
            Ok(mentions::claim_open_mentions(board, agent))
        })
    }

    /// See [`mentions::mark_answered`] (`mention.done`).
    pub fn mark_answered(
        &self,
        project: &str,
        card_id_or_code: &str,
        agent: &str,
    ) -> Result<Card, ModelError> {
        self.transact(project, |board| {
            mentions::mark_answered(board, card_id_or_code, agent)
        })
    }

    /// `mention.reply`: marks the tag answered and puts the answer in a note right of the
    /// note it answers, wired from it. Returns the answer note.
    pub fn reply_mention(
        &self,
        project: &str,
        card_id_or_code: &str,
        text: &str,
        agent: &str,
    ) -> Result<Card, ModelError> {
        self.transact(project, |board| {
            let note = mentions::mark_answered(board, card_id_or_code, agent)?;
            let mut reply = CardAddInput::new(CardKind::Note)
                .with_text(text)
                .after(note.id.clone());
            // Right of the note is where an answer goes. When that is taken (a note pinned
            // under an artboard in a row of them), the nearest free side of the note, not
            // the first clear place far down that column.
            let level = Rect::new(note.x + note.w + LINKED_GAP, note.y, note.w, note.h);
            if placement(board, level) != Point::new(level.x, level.y)
                && let Some(at) = near_part(board, &note, note.rect(), (note.w, note.h))
            {
                (reply.x, reply.y) = (Some(at.x), Some(at.y));
            }
            board.add_card(reply, Some(agent))
        })
    }
}
