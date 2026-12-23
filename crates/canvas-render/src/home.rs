//! The home screen: every board as a card with a picture of its artboards, a name filter, the
//! ways to open or make a board, and how to connect an agent.
//!
//! Like the canvas, it is painted from a borrowed view ([`HomeView`]) and touches neither disk
//! nor window. [`HomeLayout`] says where the cards are, so the app can move the selection and
//! scroll without drawing; [`draw_home`] returns the frame's hit targets, in the same
//! [`HudHitTarget`] form the canvas chrome uses.

use canvas_model::types::Rect;
use skia_safe::canvas::SrcRectConstraint;
use skia_safe::{
    Canvas, ClipOp, Color4f, FilterMode, Image, MipmapMode, Paint, RRect, SamplingOptions,
};

use crate::fallback_text;
use crate::hud::{
    HUD_THEME_TOGGLE, HUD_TOAST, HudHitTarget, command_key, draw_logo, draw_moon, draw_panel,
    draw_sun, icon_stroke,
};
use crate::overlays::caret_visible;
use crate::scene::{
    SkRect, Weight, c4, draw_pill, fill, is_dark, mono_font, sk_rect, stroke, ui_font, with_alpha,
    wrap_plain,
};
use crate::theme::Theme;

/// Back to the board that is open behind the home screen.
pub const HOME_BACK: &str = "home:back";
pub const HOME_NEW: &str = "home:new";
pub const HOME_OPEN_FOLDER: &str = "home:open-folder";
/// Opens the example deck (first run).
pub const HOME_EXAMPLE: &str = "home:example";
pub const HOME_FILTER: &str = "home:filter";
/// Prefix of a board's card, by its place among the boards shown (`home:card:2`).
pub const HOME_CARD_PREFIX: &str = "home:card:";
/// Prefix of the `⋯` button on a card (`home:more:2`).
pub const HOME_MORE_PREFIX: &str = "home:more:";
/// The menu of one card (its background swallows clicks that miss the rows).
pub const HOME_MENU: &str = "home:menu";
pub const HOME_MENU_WINDOW: &str = "home:menu:new-window";
pub const HOME_MENU_REVEAL: &str = "home:menu:reveal";
pub const HOME_MENU_COPY: &str = "home:menu:copy";
pub const HOME_MENU_REMOVE: &str = "home:menu:remove";
/// Prefix of the buttons that copy an agent's connect command (`home:connect:0`).
pub const HOME_CONNECT_PREFIX: &str = "home:connect:";
/// Everything behind the New board dialog, then the dialog and its parts.
pub const HOME_SCRIM: &str = "home:scrim";
pub const HOME_DIALOG: &str = "home:dialog";
pub const HOME_DIALOG_NAME: &str = "home:dialog:name";
pub const HOME_DIALOG_PLACE: &str = "home:dialog:place";
pub const HOME_DIALOG_CANCEL: &str = "home:dialog:cancel";
pub const HOME_DIALOG_CREATE: &str = "home:dialog:create";

/// Width over height of the picture on a card.
pub const HOME_PREVIEW_ASPECT: f32 = 1.6;

const HEADER_H: f32 = 84.0;
const FOOTER_H: f32 = 52.0;
const BUTTON_H: f32 = 34.0;
const CARD_MIN_W: f32 = 272.0;
const CARD_GAP: f32 = 20.0;
const CARD_TEXT_H: f32 = 78.0;
const CONTENT_MAX_W: f32 = 1560.0;

/// A board on the home screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct HomeCard<'a> {
    pub name: &'a str,
    /// The board's folder, written the way a person would.
    pub folder: &'a str,
    /// `12 artboards · opened yesterday`; empty until the folder has been looked at.
    pub detail: &'a str,
    /// The folder is gone.
    pub missing: bool,
    /// The board has nothing to picture, as opposed to a picture still being made.
    pub blank: bool,
    /// The board this window has open behind the home screen.
    pub open_now: bool,
    pub preview: Option<&'a Image>,
}

/// A line of text being typed into.
#[derive(Debug, Clone, Copy, Default)]
pub struct HomeField<'a> {
    pub text: &'a str,
    pub caret: usize,
    pub selection: Option<(usize, usize)>,
}

/// `Any agent` as it reads in the middle of a label: `any agent`. Names (`Claude Code`) keep
/// their capital.
fn lower_first(name: &str) -> String {
    match name.split_once(' ') {
        Some((first, rest)) if rest.chars().all(|c| !c.is_uppercase()) => {
            format!("{} {rest}", first.to_lowercase())
        }
        _ => name.to_owned(),
    }
}

/// Who can be connected, and the message to paste into its chat that connects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeConnect {
    pub client: &'static str,
    /// What Copy puts on the clipboard. Its first line is what the row shows.
    pub command: String,
}

/// The New board dialog.
#[derive(Debug, Clone, Copy)]
pub struct HomeDialog<'a> {
    pub name: HomeField<'a>,
    /// The folder the board would be made in, name included.
    pub folder: &'a str,
    /// Why it cannot be made there.
    pub problem: Option<&'a str>,
}

/// Everything one frame of the home screen needs.
pub struct HomeView<'a> {
    pub viewport: (f32, f32),
    pub theme: &'a Theme,
    /// The boards that match the filter.
    pub cards: &'a [HomeCard<'a>],
    /// Whether there is any board at all; without one the first-run screen is shown.
    pub any_boards: bool,
    pub filter: HomeField<'a>,
    /// The card the keyboard is on.
    pub selected: Option<usize>,
    /// Id of the target under the pointer.
    pub hovered: Option<&'a str>,
    pub scroll: f32,
    /// The card whose menu is open.
    pub menu: Option<usize>,
    pub dialog: Option<HomeDialog<'a>>,
    /// Name of the board open behind the home screen.
    pub back: Option<&'a str>,
    /// The connect commands, one per agent.
    pub connect: &'a [HomeConnect],
    pub toast: Option<&'a str>,
}

/// Where the cards are for a window size and a number of boards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HomeLayout {
    pub columns: usize,
    /// The part of the window the cards scroll in.
    pub area: Rect,
    /// Size of one card.
    pub card: (f64, f64),
    pub max_scroll: f64,
    left: f64,
}

impl HomeLayout {
    pub fn new(viewport: (f32, f32), count: usize) -> Self {
        let (x, w) = content_span(viewport.0);
        let columns = (((w + CARD_GAP) / (CARD_MIN_W + CARD_GAP)).floor() as usize).max(1);
        let card_w = ((w - CARD_GAP * (columns as f32 - 1.0)) / columns as f32).floor();
        let card_h = (card_w / HOME_PREVIEW_ASPECT).floor() + CARD_TEXT_H;
        let area_h = (viewport.1 - HEADER_H - FOOTER_H).max(0.0);
        let rows = count.div_ceil(columns) as f32;
        // A little room above the first row for its selection ring, more below the last.
        let content = 4.0 + rows * (card_h + CARD_GAP) + 8.0;
        Self {
            columns,
            area: Rect::new(
                0.0,
                f64::from(HEADER_H),
                f64::from(viewport.0.max(0.0)),
                f64::from(area_h),
            ),
            card: (f64::from(card_w), f64::from(card_h)),
            max_scroll: f64::from((content - area_h).max(0.0)),
            left: f64::from(x),
        }
    }

    /// Where card `index` is on screen when scrolled by `scroll`.
    pub fn card_rect(&self, index: usize, scroll: f64) -> Rect {
        let gap = f64::from(CARD_GAP);
        let (w, h) = self.card;
        let (row, column) = (index / self.columns, index % self.columns);
        Rect::new(
            self.left + column as f64 * (w + gap),
            self.area.y + 4.0 + row as f64 * (h + gap) - scroll,
            w,
            h,
        )
    }

    /// The scroll closest to `scroll` that shows the whole of card `index`.
    pub fn scroll_to_show(&self, index: usize, scroll: f64) -> f64 {
        let card = self.card_rect(index, 0.0);
        let lowest = card.bottom() + 12.0 - self.area.bottom();
        let highest = card.y - self.area.y - 4.0;
        scroll.max(lowest).min(highest).clamp(0.0, self.max_scroll)
    }

    /// The cards at least partly on screen, with one row more on either side.
    pub fn cards_near(&self, scroll: f64, count: usize) -> std::ops::Range<usize> {
        let row_h = self.card.1 + f64::from(CARD_GAP);
        let first = (scroll / row_h).floor().max(0.0) as usize;
        let last = ((scroll + self.area.h) / row_h).ceil().max(0.0) as usize;
        let from = first.saturating_sub(1) * self.columns;
        let to = (last + 1) * self.columns;
        from.min(count)..to.min(count)
    }
}

/// Left edge and width of the content in a window `vw` wide.
fn content_span(vw: f32) -> (f32, f32) {
    let margin = if vw < 800.0 { 20.0 } else { 40.0 };
    let w = (vw - margin * 2.0).clamp(120.0, CONTENT_MAX_W);
    (((vw - w) / 2.0).max(margin).floor(), w)
}

/// Paints the home screen and returns this frame's hit targets, topmost last.
pub fn draw_home(canvas: &Canvas, view: &HomeView<'_>) -> Vec<HudHitTarget> {
    let painter = Painter {
        canvas,
        view,
        theme: view.theme,
    };
    let mut targets = Vec::new();
    canvas.clear(c4(view.theme.canvas_bg));
    if view.any_boards {
        painter.cards(&mut targets);
        painter.header(&mut targets);
        painter.footer(&mut targets);
        if let Some(index) = view.menu {
            painter.card_menu(index, &mut targets);
        }
    } else {
        painter.first_run(&mut targets);
        painter.header(&mut targets);
    }
    if let Some(dialog) = &view.dialog {
        painter.dialog(dialog, &mut targets);
    }
    painter.toast(&mut targets);
    targets
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Plain,
    /// The one thing most people came to do.
    Primary,
    Disabled,
}

struct Painter<'s, 'a> {
    canvas: &'s Canvas,
    view: &'s HomeView<'a>,
    theme: &'a Theme,
}

impl Painter<'_, '_> {
    fn text(&self, s: &str, x: f32, cy: f32, font: &skia_safe::Font, color: Color4f) {
        fallback_text::draw(self.canvas, font, s, x, cy, color);
    }

    fn hovered(&self, id: &str) -> bool {
        self.view.hovered == Some(id)
    }

    fn muted(&self) -> Color4f {
        c4(self.theme.text_muted)
    }

    fn button_width(label: &str) -> f32 {
        fallback_text::width(&ui_font(12.5, Weight::Medium), label) + 28.0
    }

    fn button(&self, r: SkRect, label: &str, id: &str, look: Look, out: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let rr = RRect::new_rect_xy(r, 8.0, 8.0);
        let hot = self.hovered(id) && look != Look::Disabled;
        let color = match look {
            Look::Primary => {
                self.canvas.draw_rrect(rr, &fill(c4(theme.accent)));
                if hot {
                    let glow = Color4f::new(1.0, 1.0, 1.0, 0.10);
                    self.canvas.draw_rrect(rr, &fill(glow));
                }
                Color4f::new(1.0, 1.0, 1.0, 1.0)
            }
            Look::Plain | Look::Disabled => {
                self.canvas.draw_rrect(rr, &fill(c4(theme.surface)));
                if hot {
                    let tint = with_alpha(c4(theme.text), 0.06);
                    self.canvas.draw_rrect(rr, &fill(tint));
                }
                self.canvas
                    .draw_rrect(rr, &stroke(c4(theme.hud_border), 1.0));
                let strength = if look == Look::Disabled { 0.4 } else { 1.0 };
                with_alpha(c4(theme.text), strength)
            }
        };
        let font = ui_font(12.5, Weight::Medium);
        let label = fallback_text::cut_end(&font, label, r.width() - 12.0);
        let x = r.center_x() - fallback_text::width(&font, &label) / 2.0;
        self.text(&label, x, r.center_y(), &font, color);
        out.push(HudHitTarget::new(id, r));
    }

    /// A one-line text field with its caret.
    fn field(&self, r: SkRect, field: &HomeField<'_>, placeholder: &str, focused: bool) {
        let theme = self.theme;
        let canvas = self.canvas;
        let font = ui_font(13.0, Weight::Regular);
        let inner_w = r.width();
        let to =
            |at: usize| fallback_text::width(&font, field.text.get(..at).unwrap_or(field.text));
        // Keep the caret inside the field when the text is wider than it.
        let caret_x = to(field.caret);
        let shift = (caret_x + 2.0 - inner_w).max(0.0);
        canvas.save();
        canvas.clip_rect(r.with_outset((2.0, 0.0)), ClipOp::Intersect, true);
        if let Some((from, until)) = field.selection.filter(|_| focused) {
            canvas.draw_rect(
                SkRect::from_ltrb(
                    r.left() - shift + to(from),
                    r.center_y() - 9.0,
                    r.left() - shift + to(until),
                    r.center_y() + 9.0,
                ),
                &fill(c4(theme.selection_fill)),
            );
        }
        let (text, color) = if field.text.is_empty() {
            (placeholder, with_alpha(self.muted(), 0.85))
        } else {
            (field.text, c4(theme.text))
        };
        self.text(text, r.left() - shift, r.center_y(), &font, color);
        if focused && caret_visible() {
            canvas.draw_rect(
                SkRect::from_xywh(r.left() - shift + caret_x, r.center_y() - 8.0, 1.5, 16.0),
                &fill(c4(theme.accent)),
            );
        }
        canvas.restore();
    }

    // -- header and footer -------------------------------------------------------------

    fn header(&self, out: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let canvas = self.canvas;
        let (vw, _) = self.view.viewport;
        let (x0, w) = content_span(vw);
        let right = x0 + w;
        canvas.draw_rect(SkRect::from_wh(vw, HEADER_H), &fill(c4(theme.canvas_bg)));
        if self.view.scroll > 0.5 {
            self.rule(HEADER_H);
        }
        let cy = 42.0;
        let top = cy - BUTTON_H / 2.0;

        // Right to left: make, open, theme, filter.
        let mut x = right;
        if self.view.any_boards {
            for (label, id, look) in [
                ("New board…", HOME_NEW, Look::Primary),
                ("Open folder…", HOME_OPEN_FOLDER, Look::Plain),
            ] {
                let bw = Self::button_width(label);
                x -= bw;
                let r = SkRect::from_xywh(x, top, bw, BUTTON_H);
                self.button(r, label, id, look, out);
                x -= 8.0;
            }
        }
        x -= BUTTON_H;
        let toggle = SkRect::from_xywh(x, top, BUTTON_H, BUTTON_H);
        self.button(toggle, "", HUD_THEME_TOGGLE, Look::Plain, out);
        let icon = if is_dark(theme) { draw_moon } else { draw_sun };
        icon(canvas, toggle.center_x(), toggle.center_y(), c4(theme.text));
        x -= 8.0;

        // Left: the mark, and the way back to the board behind.
        draw_logo(canvas, theme, x0, cy - 12.0, 24.0);
        let mut left = x0 + 24.0 + 12.0;
        let title = ui_font(20.0, Weight::Bold);
        if x - left > 120.0 {
            self.text("Boards", left, cy, &title, c4(theme.text));
            left += fallback_text::width(&title, "Boards") + 20.0;
        }
        let filter_w = if self.view.any_boards { 240.0 } else { 0.0 };
        if let Some(name) = self.view.back {
            let font = ui_font(12.5, Weight::Medium);
            let room = x - left - filter_w - 16.0;
            let label = format!("Back to {name}");
            let bw = (fallback_text::width(&font, &label) + 40.0).min(room);
            if bw > 90.0 {
                let r = SkRect::from_xywh(left, top, bw, BUTTON_H);
                self.button(r, "", HOME_BACK, Look::Plain, out);
                let color = c4(theme.text);
                self.chevron_left(r.left() + 13.0, cy, color);
                let label = fallback_text::cut_end(&font, &label, bw - 36.0);
                self.text(&label, r.left() + 24.0, cy, &font, color);
                left += bw + 16.0;
            }
        }
        if self.view.any_boards {
            let fw = (x - left).min(filter_w);
            if fw > 70.0 {
                let r = SkRect::from_xywh(x - fw, top, fw, BUTTON_H);
                let rr = RRect::new_rect_xy(r, 8.0, 8.0);
                canvas.draw_rrect(rr, &fill(c4(theme.surface)));
                let typing = !self.view.filter.text.is_empty();
                let edge = if typing {
                    theme.selection
                } else {
                    theme.hud_border
                };
                canvas.draw_rrect(rr, &stroke(c4(edge), 1.0));
                let line = icon_stroke(self.muted(), 1.5);
                canvas.draw_circle((r.left() + 16.0, cy - 1.0), 4.5, &line);
                canvas.draw_line(
                    (r.left() + 19.4, cy + 2.4),
                    (r.left() + 22.5, cy + 5.5),
                    &line,
                );
                let inner =
                    SkRect::from_ltrb(r.left() + 31.0, r.top(), r.right() - 10.0, r.bottom());
                let focused = self.view.dialog.is_none();
                self.field(inner, &self.view.filter, "Filter by name", focused);
                out.push(HudHitTarget::new(HOME_FILTER, r));
            }
        }
    }

    /// A HUD panel nothing shows through: the cards under it are full of text.
    fn solid_panel(&self, r: SkRect, radius: f32) {
        draw_panel(self.canvas, self.theme, r, radius);
        let rr = RRect::new_rect_xy(r, radius, radius);
        self.canvas.draw_rrect(rr, &fill(c4(self.theme.surface)));
        self.canvas
            .draw_rrect(rr, &stroke(c4(self.theme.hud_border), 1.0));
    }

    fn rule(&self, y: f32) {
        self.canvas.draw_line(
            (0.0, y),
            (self.view.viewport.0, y),
            &stroke(c4(self.theme.hud_border), 1.0),
        );
    }

    fn chevron_left(&self, x: f32, cy: f32, color: Color4f) {
        let line = icon_stroke(color, 1.5);
        self.canvas
            .draw_line((x + 2.0, cy - 4.0), (x - 2.0, cy), &line);
        self.canvas
            .draw_line((x - 2.0, cy), (x + 2.0, cy + 4.0), &line);
    }

    /// How to connect an agent, and the keys, along the bottom.
    fn footer(&self, out: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let (vw, vh) = self.view.viewport;
        let (x0, w) = content_span(vw);
        let top = vh - FOOTER_H;
        let cy = top + FOOTER_H / 2.0;
        self.canvas.draw_rect(
            SkRect::from_ltrb(0.0, top, vw, vh),
            &fill(c4(theme.canvas_bg)),
        );
        self.rule(top);
        let font = ui_font(12.0, Weight::Regular);
        let label = "Connect an agent";
        self.text(label, x0, cy, &font, self.muted());
        let mut x = x0 + fallback_text::width(&font, label) + 12.0;
        for (index, connect) in self.view.connect.iter().enumerate() {
            let label = format!("Copy for {}", lower_first(connect.client));
            let bw = Self::button_width(&label);
            if x + bw > x0 + w {
                return;
            }
            let r = SkRect::from_xywh(x, cy - 14.0, bw, 28.0);
            let id = format!("{HOME_CONNECT_PREFIX}{index}");
            self.button(r, &label, &id, Look::Plain, out);
            x += bw + 8.0;
        }
        let keys = format!(
            "Enter opens   ·   {} in a new window   ·   {} new board   ·   {} open folder",
            command_key("Enter"),
            command_key("N"),
            command_key("O")
        );
        let kw = fallback_text::width(&font, &keys);
        if x0 + w - kw > x + 16.0 {
            self.text(&keys, x0 + w - kw, cy, &font, self.muted());
        }
    }

    // -- cards ---------------------------------------------------------------------------

    fn cards(&self, out: &mut Vec<HudHitTarget>) {
        let view = self.view;
        let layout = HomeLayout::new(view.viewport, view.cards.len());
        let area = sk_rect(layout.area);
        self.canvas.save();
        self.canvas.clip_rect(area, ClipOp::Intersect, true);
        for (index, card) in view.cards.iter().enumerate() {
            let r = sk_rect(layout.card_rect(index, f64::from(view.scroll)));
            if r.bottom() < area.top() || r.top() > area.bottom() {
                continue;
            }
            self.card(index, card, r, area, out);
        }
        self.canvas.restore();
        if view.cards.is_empty() {
            let font = ui_font(14.0, Weight::Regular);
            let line = format!("No board is called “{}”", view.filter.text.trim());
            let line = fallback_text::cut_end(&font, &line, area.width() - 40.0);
            let x = area.center_x() - fallback_text::width(&font, &line) / 2.0;
            let y = area.top() + area.height() * 0.4;
            self.text(&line, x, y, &font, self.muted());
            let hint = "Esc shows every board again";
            let small = ui_font(12.0, Weight::Regular);
            let x = area.center_x() - fallback_text::width(&small, hint) / 2.0;
            self.text(hint, x, y + 24.0, &small, self.muted());
        }
    }

    fn card(
        &self,
        index: usize,
        card: &HomeCard<'_>,
        r: SkRect,
        area: SkRect,
        out: &mut Vec<HudHitTarget>,
    ) {
        let theme = self.theme;
        let canvas = self.canvas;
        let id = format!("{HOME_CARD_PREFIX}{index}");
        let more_id = format!("{HOME_MORE_PREFIX}{index}");
        let selected = self.view.selected == Some(index);
        let hot = self.hovered(&id) || self.hovered(&more_id) || self.view.menu == Some(index);
        let rr = RRect::new_rect_xy(r, 12.0, 12.0);

        canvas.draw_rrect(rr, &fill(c4(theme.surface)));
        canvas.save();
        canvas.clip_rrect(rr, ClipOp::Intersect, true);
        let picture = SkRect::from_xywh(
            r.left(),
            r.top(),
            r.width(),
            (r.width() / HOME_PREVIEW_ASPECT).floor(),
        );
        self.card_picture(card, picture);
        canvas.restore();
        canvas.draw_line(
            (r.left(), picture.bottom()),
            (r.right(), picture.bottom()),
            &stroke(c4(theme.border), 1.0),
        );
        let edge = if hot { theme.text_muted } else { theme.border };
        canvas.draw_rrect(rr, &stroke(c4(edge), 1.0));
        if selected {
            let ring = RRect::new_rect_xy(r.with_outset((1.0, 1.0)), 13.0, 13.0);
            canvas.draw_rrect(ring, &stroke(c4(theme.selection), 2.0));
        }

        let x = r.left() + 14.0;
        let inner_w = r.width() - 28.0;
        let bold = ui_font(13.5, Weight::Bold);
        let small = ui_font(11.5, Weight::Regular);
        let y = picture.bottom();
        let color = if card.missing {
            self.muted()
        } else {
            c4(theme.text)
        };
        let name = fallback_text::cut_end(&bold, card.name, inner_w - 28.0);
        self.text(&name, x, y + 21.0, &bold, color);
        let detail_color = if card.missing {
            c4(theme.danger)
        } else {
            self.muted()
        };
        let detail = fallback_text::cut_end(&small, card.detail, inner_w);
        self.text(&detail, x, y + 41.0, &small, detail_color);
        let folder = fallback_text::cut_start(&small, card.folder, inner_w);
        self.text(&folder, x, y + 59.0, &small, self.muted());

        if card.open_now {
            let font = ui_font(11.0, Weight::Medium);
            let label = "Open now";
            let w = fallback_text::width(&font, label) + 18.0;
            let pill = SkRect::from_xywh(r.left() + 10.0, r.top() + 10.0, w, 22.0);
            draw_pill(canvas, pill, c4(theme.accent), None);
            let white = Color4f::new(1.0, 1.0, 1.0, 1.0);
            self.text(label, pill.left() + 9.0, pill.center_y(), &font, white);
        }

        // Only the part of a card that shows can be clicked.
        let push = |id: String, mut r: SkRect, out: &mut Vec<HudHitTarget>| {
            if r.intersect(area) {
                out.push(HudHitTarget::new(id, r));
            }
        };
        push(id, r, out);
        let more = SkRect::from_xywh(r.right() - 38.0, y + 8.0, 28.0, 26.0);
        if self.hovered(&more_id) || self.view.menu == Some(index) {
            canvas.draw_rrect(
                RRect::new_rect_xy(more, 7.0, 7.0),
                &fill(with_alpha(c4(theme.text), 0.10)),
            );
        }
        let dots = if hot || selected { 1.0 } else { 0.55 };
        for step in [-5.0, 0.0, 5.0] {
            canvas.draw_circle(
                (more.center_x() + step, more.center_y()),
                1.5,
                &fill(with_alpha(self.muted(), dots)),
            );
        }
        push(more_id, more, out);
    }

    fn card_picture(&self, card: &HomeCard<'_>, r: SkRect) {
        let theme = self.theme;
        let canvas = self.canvas;
        canvas.draw_rect(r, &fill(c4(theme.canvas_bg)));
        if let Some(image) = card.preview {
            let mut paint = Paint::default();
            paint.set_anti_alias(true);
            if card.missing {
                paint.set_alpha_f(0.3);
            }
            let src = SkRect::from_wh(image.width() as f32, image.height() as f32);
            canvas.draw_image_rect_with_sampling_options(
                image,
                Some((&src, SrcRectConstraint::Fast)),
                r,
                SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear),
                &paint,
            );
            return;
        }
        let label = match card {
            HomeCard { missing: true, .. } => "Folder is gone",
            HomeCard { blank: true, .. } => "No artboards yet",
            _ => return,
        };
        let font = ui_font(12.0, Weight::Regular);
        let x = r.center_x() - fallback_text::width(&font, label) / 2.0;
        self.text(label, x, r.center_y(), &font, self.muted());
    }

    fn card_menu(&self, index: usize, out: &mut Vec<HudHitTarget>) {
        let view = self.view;
        let Some(card) = view.cards.get(index) else {
            return;
        };
        let layout = HomeLayout::new(view.viewport, view.cards.len());
        let anchor = sk_rect(layout.card_rect(index, f64::from(view.scroll)));
        let reveal = if cfg!(target_os = "macos") {
            "Show in Finder"
        } else {
            "Show folder"
        };
        let mut rows = Vec::new();
        if !card.missing {
            rows.push(("Open in a new window", HOME_MENU_WINDOW));
            rows.push((reveal, HOME_MENU_REVEAL));
        }
        rows.push(("Copy path", HOME_MENU_COPY));
        rows.push(("Remove from the list", HOME_MENU_REMOVE));

        let (w, row_h, pad) = (212.0, 30.0, 6.0);
        let note_h = 34.0;
        let h = pad * 2.0 + row_h * rows.len() as f32 + note_h;
        let more_top = anchor.bottom() - CARD_TEXT_H + 8.0;
        let x = (anchor.right() - 10.0 - w).max(8.0);
        let below = more_top + 30.0;
        // Above the button when there is no room under it.
        let y = if below + h > view.viewport.1 - 8.0 {
            (more_top - 4.0 - h).max(8.0)
        } else {
            below
        };
        let panel = SkRect::from_xywh(x, y, w, h);
        self.solid_panel(panel, 10.0);
        out.push(HudHitTarget::new(HOME_MENU, panel));
        let font = ui_font(12.5, Weight::Regular);
        let mut y = panel.top() + pad;
        for (label, id) in rows {
            let r = SkRect::from_xywh(x + pad, y, w - pad * 2.0, row_h);
            if self.hovered(id) {
                self.canvas.draw_rrect(
                    RRect::new_rect_xy(r, 6.0, 6.0),
                    &fill(with_alpha(c4(self.theme.text), 0.08)),
                );
            }
            let color = c4(self.theme.text);
            self.text(label, r.left() + 10.0, r.center_y(), &font, color);
            out.push(HudHitTarget::new(id, r));
            y += row_h;
        }
        let small = ui_font(11.0, Weight::Regular);
        let note = "Removing never deletes files.";
        self.text(note, x + pad + 10.0, y + 14.0, &small, self.muted());
    }

    // -- first run -----------------------------------------------------------------------

    fn first_run(&self, out: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let canvas = self.canvas;
        let (vw, vh) = self.view.viewport;
        let w = (vw - 40.0).clamp(200.0, 640.0);
        let x = ((vw - w) / 2.0).floor();
        let rows_h = 46.0 * self.view.connect.len() as f32;
        let total = 26.0 + 14.0 + 44.0 + 22.0 + BUTTON_H + 40.0 + 24.0 + rows_h + 30.0;
        let mut y = ((vh - total) * 0.45).max(HEADER_H + 8.0);

        let title = ui_font(22.0, Weight::Bold);
        self.text("No boards yet", x, y + 13.0, &title, c4(theme.text));
        y += 26.0 + 14.0;
        let body = ui_font(14.0, Weight::Regular);
        let about = "A board is a folder of .html files. Your coding agent writes them; here you \
                     see them side by side, point at things and say what to change.";
        for (from, to) in wrap_plain(about, &body, w) {
            self.text(about[from..to].trim_end(), x, y + 10.0, &body, self.muted());
            y += 22.0;
        }
        y += 22.0;

        let mut bx = x;
        for (label, id, look) in [
            ("Open the example deck", HOME_EXAMPLE, Look::Primary),
            ("New board…", HOME_NEW, Look::Plain),
            ("Open folder…", HOME_OPEN_FOLDER, Look::Plain),
        ] {
            let bw = Self::button_width(label);
            if bx > x && bx + bw > x + w {
                bx = x;
                y += BUTTON_H + 8.0;
            }
            let r = SkRect::from_xywh(bx, y, bw, BUTTON_H);
            self.button(r, label, id, look, out);
            bx += bw + 8.0;
        }
        y += BUTTON_H + 40.0;

        let bold = ui_font(13.5, Weight::Bold);
        self.text("Connect an agent", x, y + 7.0, &bold, c4(theme.text));
        y += 24.0;
        let mono = mono_font(11.5);
        let label_font = ui_font(12.5, Weight::Medium);
        let panel = SkRect::from_xywh(x, y, w, rows_h);
        let rr = RRect::new_rect_xy(panel, 10.0, 10.0);
        canvas.draw_rrect(rr, &fill(c4(theme.surface)));
        canvas.draw_rrect(rr, &stroke(c4(theme.border), 1.0));
        for (index, connect) in self.view.connect.iter().enumerate() {
            let cy = y + 23.0;
            if index > 0 {
                let line = stroke(c4(theme.border), 1.0);
                canvas.draw_line((x, y), (x + w, y), &line);
            }
            self.text(connect.client, x + 14.0, cy, &label_font, c4(theme.text));
            let copy = SkRect::from_xywh(x + w - 10.0 - 56.0, cy - 14.0, 56.0, 28.0);
            let room = copy.left() - 12.0 - (x + 112.0);
            let first_line = connect.command.lines().next().unwrap_or_default();
            let command = fallback_text::cut_end(&mono, first_line, room);
            self.text(&command, x + 112.0, cy, &mono, self.muted());
            let id = format!("{HOME_CONNECT_PREFIX}{index}");
            self.button(copy, "Copy", &id, Look::Plain, out);
            y += 46.0;
        }
        let small = ui_font(12.0, Weight::Regular);
        let note = "Paste it into your agent's chat (Claude Code, Codex, OpenCode, Cursor or any \
                    other) and it connects itself. After that, the agent works on whichever \
                    board is open.";
        for (from, to) in wrap_plain(note, &small, w) {
            self.text(note[from..to].trim_end(), x, y + 20.0, &small, self.muted());
            y += 18.0;
        }
    }

    // -- dialog and toast ----------------------------------------------------------------

    fn dialog(&self, dialog: &HomeDialog<'_>, out: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let canvas = self.canvas;
        let (vw, vh) = self.view.viewport;
        let all = SkRect::from_wh(vw, vh);
        let dim = if is_dark(theme) { 0.5 } else { 0.25 };
        canvas.draw_rect(all, &fill(Color4f::new(0.0, 0.0, 0.0, dim)));
        out.push(HudHitTarget::new(HOME_SCRIM, all));

        let (w, h) = ((vw - 32.0).clamp(240.0, 460.0), 226.0);
        let panel = SkRect::from_xywh(
            ((vw - w) / 2.0).floor(),
            ((vh - h) * 0.4).max(8.0).floor(),
            w,
            h,
        );
        self.solid_panel(panel, 14.0);
        out.push(HudHitTarget::new(HOME_DIALOG, panel));
        let x = panel.left() + 20.0;
        let right = panel.right() - 20.0;
        let mut y = panel.top() + 20.0;
        let title = ui_font(15.0, Weight::Bold);
        self.text("New board", x, y + 9.0, &title, c4(theme.text));
        y += 32.0;

        let field = SkRect::from_ltrb(x, y, right, y + 38.0);
        let rr = RRect::new_rect_xy(field, 8.0, 8.0);
        canvas.draw_rrect(rr, &fill(c4(theme.canvas_bg)));
        let edge = if dialog.problem.is_some() {
            theme.danger
        } else {
            theme.selection
        };
        canvas.draw_rrect(rr, &stroke(c4(edge), 1.5));
        self.field(field.with_inset((12.0, 0.0)), &dialog.name, "Name", true);
        out.push(HudHitTarget::new(HOME_DIALOG_NAME, field));
        y += 38.0 + 12.0;

        let small = ui_font(12.0, Weight::Regular);
        let change = "Change…";
        let bw = Self::button_width(change);
        let place = SkRect::from_xywh(right - bw, y, bw, 28.0);
        self.button(place, change, HOME_DIALOG_PLACE, Look::Plain, out);
        let label = "Folder";
        self.text(label, x, place.center_y(), &small, self.muted());
        let fx = x + fallback_text::width(&small, label) + 10.0;
        let folder = fallback_text::cut_start(&small, dialog.folder, place.left() - 12.0 - fx);
        self.text(&folder, fx, place.center_y(), &small, c4(theme.text));
        y += 28.0 + 8.0;
        if let Some(problem) = dialog.problem {
            let line = fallback_text::cut_end(&small, problem, right - x);
            self.text(&line, x, y + 9.0, &small, c4(theme.danger));
        }

        let top = panel.bottom() - 20.0 - BUTTON_H;
        let mut bx = right;
        let ready = dialog.problem.is_none();
        let look = if ready { Look::Primary } else { Look::Disabled };
        for (label, id, look) in [
            ("Create", HOME_DIALOG_CREATE, look),
            ("Cancel", HOME_DIALOG_CANCEL, Look::Plain),
        ] {
            let bw = Self::button_width(label).max(84.0);
            bx -= bw;
            let r = SkRect::from_xywh(bx, top, bw, BUTTON_H);
            self.button(r, label, id, look, out);
            bx -= 8.0;
        }
    }

    fn toast(&self, out: &mut Vec<HudHitTarget>) {
        let Some(text) = self.view.toast else {
            return;
        };
        let (vw, vh) = self.view.viewport;
        let font = ui_font(12.0, Weight::Regular);
        let room = (vw - 32.0).min(760.0);
        let text = fallback_text::cut_end(&font, &text.replace('\n', " "), room - 40.0);
        let w = fallback_text::width(&font, &text) + 40.0;
        let x = ((vw - w) / 2.0).floor();
        let r = SkRect::from_xywh(x, vh - FOOTER_H - 46.0, w, 34.0);
        self.solid_panel(r, 17.0);
        self.canvas.draw_circle(
            (r.left() + 16.0, r.center_y()),
            4.0,
            &fill(c4(self.theme.accent)),
        );
        let color = c4(self.theme.text);
        self.text(&text, r.left() + 26.0, r.center_y(), &font, color);
        out.push(HudHitTarget::new(HUD_TOAST, r));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::hud_hit_test;

    fn card(name: &str) -> HomeCard<'_> {
        HomeCard {
            name,
            folder: "~/Documents/clients/Северное сияние/2026 pitch/Canvas",
            detail: "12 artboards · opened yesterday",
            ..HomeCard::default()
        }
    }

    fn paint(view: &HomeView<'_>) -> Vec<HudHitTarget> {
        let size = (view.viewport.0 as i32, view.viewport.1 as i32);
        let mut surface = skia_safe::surfaces::raster_n32_premul(size).unwrap();
        draw_home(surface.canvas(), view)
    }

    fn connect() -> Vec<HomeConnect> {
        vec![HomeConnect {
            client: "Any agent",
            command: "Connect to Napkin Canvas: napkin mcp\nThe rest of the message.".into(),
        }]
    }

    fn view<'a>(
        theme: &'a Theme,
        viewport: (f32, f32),
        cards: &'a [HomeCard<'a>],
        connect: &'a [HomeConnect],
    ) -> HomeView<'a> {
        HomeView {
            viewport,
            theme,
            cards,
            any_boards: !cards.is_empty(),
            filter: HomeField::default(),
            selected: None,
            hovered: None,
            scroll: 0.0,
            menu: None,
            dialog: None,
            back: None,
            connect,
            toast: None,
        }
    }

    #[test]
    fn cards_keep_their_width_however_few_there_are() {
        let one = HomeLayout::new((1440.0, 900.0), 1);
        let many = HomeLayout::new((1440.0, 900.0), 12);
        assert_eq!((one.columns, one.card), (many.columns, many.card));
        assert_eq!(one.columns, 4);
        assert_eq!(one.max_scroll, 0.0);
        assert!(many.max_scroll > 0.0);
        assert_eq!(HomeLayout::new((400.0, 700.0), 5).columns, 1);
        assert_eq!(HomeLayout::new((0.0, 0.0), 0).columns, 1);
        for i in 0..12 {
            let r = many.card_rect(i, 0.0);
            assert!(r.x >= 40.0 && r.right() <= 1400.0, "{i}: {r:?}");
        }
    }

    #[test]
    fn scrolling_to_a_card_shows_all_of_it_and_moves_no_more_than_it_must() {
        let layout = HomeLayout::new((1000.0, 700.0), 30);
        let mut scroll = 0.0;
        for index in (0..30).chain((0..30).rev()) {
            scroll = layout.scroll_to_show(index, scroll);
            let r = layout.card_rect(index, scroll);
            assert!(r.y >= layout.area.y && r.bottom() <= layout.area.bottom());
            assert_eq!(layout.scroll_to_show(index, scroll), scroll);
            assert!(layout.cards_near(scroll, 30).contains(&index));
        }
        assert_eq!(scroll, 0.0, "back at the first card, back at the top");
        assert_eq!(layout.cards_near(0.0, 2), 0..2);
    }

    #[test]
    fn every_part_of_the_screen_can_be_clicked_where_it_is_drawn() {
        let connect = connect();
        let names: Vec<String> = (0..12).map(|i| format!("Доска {i}")).collect();
        let cards: Vec<HomeCard> = names.iter().map(|n| card(n)).collect();
        for theme in [Theme::DARK, Theme::LIGHT] {
            for viewport in [(1440.0, 900.0), (900.0, 600.0)] {
                let mut home = view(&theme, viewport, &cards, &connect);
                home.back = Some("deck");
                home.scroll = 40.0;
                let targets = paint(&home);
                for t in &targets {
                    assert!(t.rect.w > 0.0 && t.rect.h > 0.0, "{}", t.id);
                    if !t.id.starts_with(HOME_CARD_PREFIX) {
                        let hit = hud_hit_test(&targets, t.rect.center()).unwrap();
                        assert_eq!(hit.id, t.id, "{viewport:?}");
                    }
                }
                for id in [HOME_NEW, HOME_OPEN_FOLDER, HOME_FILTER, HUD_THEME_TOGGLE] {
                    assert!(targets.iter().any(|t| t.id == id), "{id} at {viewport:?}");
                }
                // A card scrolled under the header cannot be clicked through it.
                let first = targets.iter().find(|t| t.id == "home:card:0").unwrap();
                assert!(first.rect.y >= f64::from(HEADER_H));

                home.menu = Some(1);
                let targets = paint(&home);
                for id in [
                    HOME_MENU_WINDOW,
                    HOME_MENU_REVEAL,
                    HOME_MENU_COPY,
                    HOME_MENU_REMOVE,
                ] {
                    let t = targets.iter().find(|t| t.id == id).unwrap();
                    assert_eq!(hud_hit_test(&targets, t.rect.center()).unwrap().id, id);
                    assert!(t.rect.bottom() <= f64::from(viewport.1), "{id}");
                }
            }
        }
    }

    #[test]
    fn a_missing_board_offers_only_what_still_works() {
        let connect = connect();
        let mut gone = card("gone");
        gone.missing = true;
        let cards = [gone];
        let theme = Theme::DARK;
        let mut home = view(&theme, (1440.0, 900.0), &cards, &connect);
        home.menu = Some(0);
        let targets = paint(&home);
        let has = |id: &str| targets.iter().any(|t| t.id == id);
        assert!(has(HOME_MENU_COPY) && has(HOME_MENU_REMOVE));
        assert!(!has(HOME_MENU_WINDOW) && !has(HOME_MENU_REVEAL));
    }

    #[test]
    fn the_first_run_says_how_to_start_and_how_to_connect_an_agent() {
        let connect = connect();
        for theme in [Theme::DARK, Theme::LIGHT] {
            for viewport in [(1440.0, 900.0), (420.0, 640.0), (10.0, 10.0)] {
                let targets = paint(&view(&theme, viewport, &[], &connect));
                for id in [HOME_EXAMPLE, HOME_NEW, HOME_OPEN_FOLDER, "home:connect:0"] {
                    assert!(targets.iter().any(|t| t.id == id), "{id} at {viewport:?}");
                }
                assert!(!targets.iter().any(|t| t.id == HOME_FILTER));
            }
        }
    }

    #[test]
    fn the_dialog_covers_the_screen_behind_it() {
        let connect = connect();
        let cards = [card("deck")];
        let theme = Theme::LIGHT;
        let mut home = view(&theme, (1440.0, 900.0), &cards, &connect);
        home.dialog = Some(HomeDialog {
            name: HomeField {
                text: "Презентация",
                caret: "Презентация".len(),
                selection: Some((0, "Презентация".len())),
            },
            folder: "~/Napkin/Презентация",
            problem: None,
        });
        let targets = paint(&home);
        let new = targets.iter().find(|t| t.id == HOME_NEW).unwrap();
        let hit = hud_hit_test(&targets, new.rect.center()).unwrap();
        assert_eq!(hit.id, HOME_SCRIM);
        for id in [HOME_DIALOG_CREATE, HOME_DIALOG_CANCEL, HOME_DIALOG_PLACE] {
            let t = targets.iter().find(|t| t.id == id).unwrap();
            assert_eq!(hud_hit_test(&targets, t.rect.center()).unwrap().id, id);
        }
    }
}
