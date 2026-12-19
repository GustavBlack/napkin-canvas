//! Camera math and wire/arrow routing.
//!
//! The camera maps world to screen as `screen = world * z + (x, y)`.

use crate::types::{AreaInfo, Board, Camera, Card, CardKind, Point, Rect};

/// Furthest the camera zooms out.
pub const MIN_ZOOM: f64 = 0.04;
/// Furthest the camera zooms in.
pub const MAX_ZOOM: f64 = 8.0;

/// Clamps a zoom factor to `MIN_ZOOM..=MAX_ZOOM` (a NaN zoom becomes 1).
pub fn clamp_zoom(z: f64) -> f64 {
    if z.is_nan() {
        return 1.0;
    }
    z.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Screen point to world point.
pub fn to_world(camera: Camera, point: Point) -> Point {
    Point::new(
        (point.x - camera.x) / camera.z,
        (point.y - camera.y) / camera.z,
    )
}

/// World point to screen point.
pub fn to_screen(camera: Camera, point: Point) -> Point {
    Point::new(point.x * camera.z + camera.x, point.y * camera.z + camera.y)
}

/// Zooms to `zoom` while keeping the world point under screen `point` fixed.
pub fn zoom_at(camera: Camera, point: Point, zoom: f64) -> Camera {
    let z = clamp_zoom(zoom);
    let world = to_world(camera, point);
    Camera {
        x: point.x - world.x * z,
        y: point.y - world.y * z,
        z,
    }
}

/// Smallest rectangle holding every rectangle, or `None` for an empty slice.
pub fn bounds(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    let (mut left, mut top) = (first.x, first.y);
    let (mut right, mut bottom) = (first.right(), first.bottom());
    for rect in &rects[1..] {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.right());
        bottom = bottom.max(rect.bottom());
    }
    Some(Rect::new(left, top, right - left, bottom - top))
}

/// Camera that centres `rect` in the viewport with `padding` on every side, never zooming in
/// past `max_zoom`.
pub fn fit(rect: Rect, viewport_w: f64, viewport_h: f64, padding: f64, max_zoom: f64) -> Camera {
    let z = clamp_zoom(
        max_zoom
            .min((viewport_w - padding * 2.0) / rect.w.max(1.0))
            .min((viewport_h - padding * 2.0) / rect.h.max(1.0)),
    );
    let centre = rect.center();
    Camera {
        x: viewport_w / 2.0 - centre.x * z,
        y: viewport_h / 2.0 - centre.y * z,
        z,
    }
}

/// How far to slide a span `start..end` so it sits inside `low..high`; 0 when it already does
/// or cannot fit at all.
fn slid(start: f64, end: f64, low: f64, high: f64) -> f64 {
    if end - start > high - low {
        0.0
    } else if start < low {
        low - start
    } else if end > high {
        high - end
    } else {
        0.0
    }
}

/// Pans (never zooms) the camera just enough that `rect` is clear of the screen insets:
/// `top`/`bottom` chrome and `side` margins. A rect too big to fit on an axis stays put on it.
pub fn nudged(
    camera: Camera,
    vw: f64,
    vh: f64,
    rect: Rect,
    top: f64,
    bottom: f64,
    side: f64,
) -> Camera {
    let left = rect.x * camera.z + camera.x;
    let upper = rect.y * camera.z + camera.y;
    Camera {
        x: camera.x + slid(left, left + rect.w * camera.z, side, vw - side),
        y: camera.y + slid(upper, upper + rect.h * camera.z, top, vh - bottom),
        z: camera.z,
    }
}

/// Zooms out to also show a freshly placed rect that landed off screen, or `None` when it is
/// already in view or showing it would shrink the view below 40% of the current zoom.
pub fn widened(camera: Camera, vw: f64, vh: f64, fresh: Rect) -> Option<Camera> {
    let seen = Rect::new(
        -camera.x / camera.z,
        -camera.y / camera.z,
        vw / camera.z,
        vh / camera.z,
    );
    let edge = 28.0 / camera.z;
    let chrome = 110.0 / camera.z;
    let inside = fresh.x >= seen.x + edge
        && fresh.y >= seen.y + chrome / 2.0
        && fresh.right() <= seen.right() - edge
        && fresh.bottom() <= seen.bottom() - chrome;
    if inside {
        return None;
    }
    let both = bounds(&[seen, fresh])?;
    let wider = fit(both, vw, vh, 96.0, camera.z);
    (wider.z >= camera.z * 0.4).then_some(wider)
}

/// Whether two rectangles overlap (touching edges do not count).
pub fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

/// One step of a wire path after its implicit move-to `start`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WireSegment {
    LineTo(Point),
    QuadTo { ctrl: Point, to: Point },
}

impl WireSegment {
    /// Where the segment ends.
    pub fn end(&self) -> Point {
        match *self {
            Self::LineTo(to) | Self::QuadTo { to, .. } => to,
        }
    }
}

/// A routed wire or arrow: a path from `start` through `segments` to `end`, a `mid` point for a
/// label or delete handle, and a three-point arrow head (`wing, tip, wing`).
#[derive(Debug, Clone, PartialEq)]
pub struct WirePath {
    pub mid: Point,
    pub start: Point,
    pub end: Point,
    pub segments: Vec<WireSegment>,
    pub arrow_head: [Point; 3],
}

impl WirePath {
    /// The wire as an SVG path (`M…L…Q…`), matching the TypeScript `line` string.
    pub fn svg_path(&self) -> String {
        let mut out = format!("M{},{}", self.start.x, self.start.y);
        for segment in &self.segments {
            match segment {
                WireSegment::LineTo(p) => out.push_str(&format!("L{},{}", p.x, p.y)),
                WireSegment::QuadTo { ctrl, to } => {
                    out.push_str(&format!("Q{},{} {},{}", ctrl.x, ctrl.y, to.x, to.y))
                }
            }
        }
        out
    }

    /// The arrow head as an SVG path, matching the TypeScript `head` string.
    pub fn svg_head(&self) -> String {
        let [a, b, c] = self.arrow_head;
        format!("M{},{}L{},{}L{},{}", a.x, a.y, b.x, b.y, c.x, c.y)
    }
}

/// JavaScript `Math.sign`: 0 stays 0 (unlike `f64::signum`).
fn sign(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// How shown cards join, read left to right like a node graph: a wire from the right side of
/// `from` into the left side of `to`, or, for a card that starts under `from`, down from under
/// it and into that card's side. Wires that leave one card or reach one card each turn in a
/// lane of their own (`lane` counts from the middle one, of `lanes`), so they fan out instead
/// of running on top of each other. `None` when the cards sit too close to route between.
pub fn wire(from: Rect, to: Rect, lane: f64, lanes: usize, gap: f64) -> Option<WirePath> {
    let end = Point::new(to.x - gap, to.y + to.h / 2.0);
    let arrow_head = [
        Point::new(end.x - 8.0, end.y - 4.0),
        end,
        Point::new(end.x - 8.0, end.y + 4.0),
    ];
    let start = Point::new(from.right() + gap, from.y + from.h / 2.0);
    let run = end.x - start.x;
    if run >= 24.0 {
        let fall = end.y - start.y;
        let side = sign(fall);
        let lanes = lanes.max(1) as f64;
        let x = (start.x + end.x) / 2.0 - side * lane * 14f64.min((run - 24.0) / lanes);
        let turn = 12f64.min(fall.abs() / 2.0).min(x - start.x).min(end.x - x);
        return Some(WirePath {
            mid: Point::new(x, (start.y + end.y) / 2.0),
            start,
            end,
            segments: vec![
                WireSegment::LineTo(Point::new(x - turn, start.y)),
                WireSegment::QuadTo {
                    ctrl: Point::new(x, start.y),
                    to: Point::new(x, start.y + side * turn),
                },
                WireSegment::LineTo(Point::new(x, end.y - side * turn)),
                WireSegment::QuadTo {
                    ctrl: Point::new(x, end.y),
                    to: Point::new(x + turn, end.y),
                },
                WireSegment::LineTo(end),
            ],
            arrow_head,
        });
    }
    let x = from.x + 36.0;
    let turn = 14.0;
    if to.y < from.bottom() + 24.0 || end.x < x + turn + 12.0 {
        return None;
    }
    Some(WirePath {
        mid: Point::new(x, end.y),
        start: Point::new(x, from.bottom() + gap),
        end,
        segments: vec![
            WireSegment::LineTo(Point::new(x, end.y - turn)),
            WireSegment::QuadTo {
                ctrl: Point::new(x, end.y),
                to: Point::new(x + turn, end.y),
            },
            WireSegment::LineTo(end),
        ],
        arrow_head,
    })
}

/// Where a ray from the centre of `rect` toward `toward` leaves the rect plus `gap`, and how
/// far along the ray that is.
fn exit(rect: Rect, toward: Point, gap: f64) -> (Point, f64) {
    let centre = rect.center();
    let dx = toward.x - centre.x;
    let dy = toward.y - centre.y;
    let length = dx.hypot(dy);
    if length == 0.0 {
        return (centre, 0.0);
    }
    let tx = if dx != 0.0 {
        (rect.w / 2.0 + gap) / dx.abs()
    } else {
        f64::INFINITY
    };
    let ty = if dy != 0.0 {
        (rect.h / 2.0 + gap) / dy.abs()
    } else {
        f64::INFINITY
    };
    let t = tx.min(ty);
    (Point::new(centre.x + dx * t, centre.y + dy * t), t * length)
}

fn straight(from: Rect, target: Point, end: (Point, f64), gap: f64) -> Option<WirePath> {
    let centre = from.center();
    let start = exit(from, target, gap);
    let length = (target.x - centre.x).hypot(target.y - centre.y);
    if start.1 + end.1 >= length - 4.0 {
        return None;
    }
    let (start, end) = (start.0, end.0);
    let angle = (end.y - start.y).atan2(end.x - start.x);
    let wing = |turn: f64| {
        Point::new(
            end.x - 9.0 * (angle + turn).cos(),
            end.y - 9.0 * (angle + turn).sin(),
        )
    };
    Some(WirePath {
        mid: Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0),
        start,
        end,
        segments: vec![WireSegment::LineTo(end)],
        arrow_head: [wing(0.42), end, wing(-0.42)],
    })
}

/// A straight arrow between the edges of two rects, aimed centre to centre. `None` when the
/// rects overlap or nearly touch.
pub fn arrow(from: Rect, to: Rect, gap: f64) -> Option<WirePath> {
    let target = to.center();
    straight(from, target, exit(to, from.center(), gap), gap)
}

/// A straight arrow from the edge of a rect to a point (e.g. while dragging a new connection).
pub fn arrow_to_point(from: Rect, to: Point, gap: f64) -> Option<WirePath> {
    straight(from, to, (to, 0.0), gap)
}

fn within(card: &Card, area: &Card) -> bool {
    let c = card.rect().center();
    c.x >= area.x && c.x <= area.x + area.w && c.y >= area.y && c.y <= area.y + area.h
}

/// Every named area on the board with the ids of the cards whose centres sit inside it.
pub fn areas(board: &Board) -> Vec<AreaInfo> {
    board
        .cards
        .iter()
        .filter(|card| card.kind == CardKind::Area)
        .map(|area| AreaInfo {
            id: area.id.clone(),
            name: area.title.clone().unwrap_or_default(),
            x: area.x,
            y: area.y,
            w: area.w,
            h: area.h,
            cards: board
                .cards
                .iter()
                .filter(|card| card.id != area.id && within(card, area))
                .map(|card| card.id.clone())
                .collect(),
        })
        .collect()
}
