//! Core board model, spatial placement, areas, mentions, camera/wire geometry, presence,
//! undo/redo history and atomic store for `napkin-canvas`. Pure Rust: no GUI, Skia or Blitz.

pub mod boards;
pub mod geometry;
pub mod history;
pub mod mentions;
pub mod placement;
pub mod presence;
pub mod store;
pub mod types;

pub use boards::{BoardList, BoardRecord, BoardSummary, find_boards, summarize};
pub use geometry::{
    MAX_ZOOM, MIN_ZOOM, WirePath, WireSegment, areas, arrow, arrow_to_point, bounds, clamp_zoom,
    fit, intersects, nudged, to_screen, to_world, widened, wire, zoom_at,
};
pub use history::{DEFAULT_HISTORY_CAPACITY, History};
pub use mentions::{
    ANYONE, claim_open_mentions, extract_mentions, mark_answered, only_tags, tag_names,
};
pub use placement::{
    DEFAULT_CARD_SIZE, artboard_frame, artboard_grid_positions, artboard_row_position,
    auto_placement, beside, make_room_beside, near_part, next_sheet_number, placement, sheet_code,
};
pub use presence::{
    AGENT_PALETTE, DEFAULT_CLAIM_TTL_MS, MESSAGE_CAPACITY, PresenceHub, agent_color, now_ms,
    sanitize_agent_name,
};
pub use store::{
    AREA_INSET, AREA_TAB, SNAPSHOT_AFTER_LOSING, SNAPSHOTS_KEPT, Store, find_area, find_card,
    safe_name,
};
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// A scratch store root removed on drop.
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("canvas-model-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn store(&self) -> Store {
            Store::new(self.0.clone())
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn card(kind: CardKind, x: f64, y: f64, w: f64, h: f64) -> Card {
        Card::new(kind, Rect::new(x, y, w, h))
    }

    fn tagged_note(text: &str) -> Card {
        let mut note = card(CardKind::Note, 0.0, 0.0, 260.0, 170.0);
        note.text = Some(text.to_string());
        note
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn close_pt(a: Point, b: Point) -> bool {
        close(a.x, b.x) && close(a.y, b.y)
    }

    /// No two non-floating cards come within `placement::MARGIN` of each other.
    fn assert_clear(board: &Board) {
        let solid: Vec<&Card> = board
            .cards
            .iter()
            .filter(|c| !c.kind.is_floating())
            .collect();
        for (i, a) in solid.iter().enumerate() {
            for b in &solid[i + 1..] {
                let grown = Rect::new(a.x - 19.9, a.y - 19.9, a.w + 39.8, a.h + 39.8);
                assert!(
                    !intersects(grown, b.rect()),
                    "{:?} {:?} overlaps {:?} {:?}",
                    a.kind,
                    a.rect(),
                    b.kind,
                    b.rect()
                );
            }
        }
    }

    mod geometry_tests {
        use super::*;

        #[test]
        fn clamp_zoom_limits() {
            assert_eq!(clamp_zoom(0.001), MIN_ZOOM);
            assert_eq!(clamp_zoom(100.0), MAX_ZOOM);
            assert_eq!(clamp_zoom(1.5), 1.5);
            assert_eq!(clamp_zoom(f64::NAN), 1.0);
        }

        #[test]
        fn world_screen_round_trip() {
            let camera = Camera {
                x: 120.0,
                y: -40.0,
                z: 0.5,
            };
            let p = Point::new(300.0, 200.0);
            let world = to_world(camera, p);
            assert!(close_pt(world, Point::new(360.0, 480.0)));
            assert!(close_pt(to_screen(camera, world), p));
        }

        #[test]
        fn zoom_at_keeps_point_fixed() {
            let camera = Camera::default();
            let anchor = Point::new(400.0, 300.0);
            let before = to_world(camera, anchor);
            let zoomed = zoom_at(camera, anchor, 2.0);
            assert_eq!(zoomed.z, 2.0);
            assert!(close_pt(to_world(zoomed, anchor), before));
            assert_eq!(zoom_at(camera, anchor, 50.0).z, MAX_ZOOM);
        }

        #[test]
        fn bounds_of_rects() {
            assert_eq!(bounds(&[]), None);
            let b = bounds(&[
                Rect::new(10.0, 20.0, 100.0, 50.0),
                Rect::new(-5.0, 40.0, 20.0, 100.0),
            ])
            .unwrap();
            assert_eq!(b, Rect::new(-5.0, 20.0, 115.0, 120.0));
        }

        #[test]
        fn fit_centres_and_caps_zoom() {
            let camera = fit(Rect::new(0.0, 0.0, 100.0, 100.0), 800.0, 600.0, 72.0, 1.0);
            assert_eq!(
                camera,
                Camera {
                    x: 350.0,
                    y: 250.0,
                    z: 1.0
                }
            );
            let wide = fit(Rect::new(0.0, 0.0, 4000.0, 1000.0), 800.0, 600.0, 72.0, 1.0);
            assert!(close(wide.z, (800.0 - 144.0) / 4000.0));
            let centre = to_screen(wide, Point::new(2000.0, 500.0));
            assert!(close_pt(centre, Point::new(400.0, 300.0)));
        }

        #[test]
        fn nudged_pans_rect_into_view() {
            let camera = Camera {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            };
            // Off the left edge and under the top chrome.
            let moved = nudged(
                camera,
                800.0,
                600.0,
                Rect::new(-50.0, 10.0, 100.0, 100.0),
                60.0,
                80.0,
                16.0,
            );
            assert_eq!(
                moved,
                Camera {
                    x: 66.0,
                    y: 50.0,
                    z: 1.0
                }
            );
            // Already clear: unchanged.
            let rect = Rect::new(100.0, 100.0, 100.0, 100.0);
            assert_eq!(nudged(camera, 800.0, 600.0, rect, 60.0, 80.0, 16.0), camera);
            // Too tall to fit: vertical stays.
            let tall = nudged(
                camera,
                800.0,
                600.0,
                Rect::new(100.0, -500.0, 100.0, 2000.0),
                60.0,
                80.0,
                16.0,
            );
            assert_eq!(tall.y, 0.0);
        }

        #[test]
        fn widened_only_when_off_screen() {
            let camera = Camera {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            };
            assert_eq!(
                widened(camera, 1000.0, 800.0, Rect::new(100.0, 100.0, 200.0, 100.0)),
                None
            );
            let wider = widened(
                camera,
                1000.0,
                800.0,
                Rect::new(1100.0, 100.0, 200.0, 100.0),
            )
            .unwrap();
            assert!(wider.z < 1.0 && wider.z >= 0.4);
            // Far away: zooming out that much would lose the view.
            assert_eq!(
                widened(camera, 1000.0, 800.0, Rect::new(50_000.0, 0.0, 10.0, 10.0)),
                None
            );
        }

        #[test]
        fn intersects_excludes_touching() {
            let a = Rect::new(0.0, 0.0, 10.0, 10.0);
            assert!(intersects(a, Rect::new(5.0, 5.0, 10.0, 10.0)));
            assert!(!intersects(a, Rect::new(10.0, 0.0, 10.0, 10.0)));
            assert!(!intersects(a, Rect::new(0.0, 11.0, 10.0, 10.0)));
        }

        #[test]
        fn wire_routes_right_then_turns() {
            let from = Rect::new(0.0, 0.0, 100.0, 50.0);
            let to = Rect::new(300.0, 100.0, 100.0, 50.0);
            let path = wire(from, to, 0.0, 1, 7.0).unwrap();
            assert_eq!(path.start, Point::new(107.0, 25.0));
            assert_eq!(path.end, Point::new(293.0, 125.0));
            assert_eq!(path.mid, Point::new(200.0, 75.0));
            assert_eq!(
                path.svg_path(),
                "M107,25L188,25Q200,25 200,37L200,113Q200,125 212,125L293,125"
            );
            assert_eq!(path.svg_head(), "M285,121L293,125L285,129");
            assert_eq!(path.segments.last().unwrap().end(), path.end);
        }

        #[test]
        fn wire_level_cards_is_straight() {
            let path = wire(
                Rect::new(0.0, 0.0, 100.0, 50.0),
                Rect::new(300.0, 0.0, 100.0, 50.0),
                0.0,
                1,
                7.0,
            )
            .unwrap();
            assert!(path.segments.iter().all(|s| s.end().y == 25.0));
        }

        #[test]
        fn wire_lanes_fan_out() {
            let from = Rect::new(0.0, 0.0, 100.0, 50.0);
            let to = Rect::new(400.0, 200.0, 100.0, 50.0);
            let a = wire(from, to, -1.0, 3, 7.0).unwrap();
            let b = wire(from, to, 0.0, 3, 7.0).unwrap();
            let c = wire(from, to, 1.0, 3, 7.0).unwrap();
            assert!(a.mid.x > b.mid.x && b.mid.x > c.mid.x);
            // lanes = 0 is treated as one lane rather than dividing by zero.
            assert!(wire(from, to, 1.0, 0, 7.0).unwrap().mid.x.is_finite());
        }

        #[test]
        fn wire_drops_down_into_card_below() {
            let from = Rect::new(0.0, 0.0, 100.0, 100.0);
            let to = Rect::new(100.0, 200.0, 100.0, 50.0);
            let path = wire(from, to, 0.0, 1, 7.0).unwrap();
            assert_eq!(path.start, Point::new(36.0, 107.0));
            assert_eq!(path.mid, Point::new(36.0, 225.0));
            assert_eq!(path.svg_path(), "M36,107L36,211Q36,225 50,225L93,225");
            // Directly under, with no room to turn into its side.
            assert_eq!(
                wire(from, Rect::new(50.0, 200.0, 100.0, 50.0), 0.0, 1, 7.0),
                None
            );
            // Overlapping side by side.
            assert_eq!(
                wire(from, Rect::new(110.0, 0.0, 100.0, 100.0), 0.0, 1, 7.0),
                None
            );
        }

        #[test]
        fn arrow_between_edges() {
            let path = arrow(
                Rect::new(0.0, 0.0, 100.0, 100.0),
                Rect::new(300.0, 0.0, 100.0, 100.0),
                7.0,
            )
            .unwrap();
            assert!(close_pt(path.start, Point::new(107.0, 50.0)));
            assert!(close_pt(path.end, Point::new(293.0, 50.0)));
            assert!(close_pt(path.mid, Point::new(200.0, 50.0)));
            assert_eq!(path.arrow_head[1], path.end);
            let wing = path.arrow_head[0];
            assert!(close(wing.x, 293.0 - 9.0 * 0.42f64.cos()));
            assert!(close(wing.y, 50.0 - 9.0 * 0.42f64.sin()));
            // Diagonal arrows leave through the nearer side.
            let diagonal = arrow(
                Rect::new(0.0, 0.0, 100.0, 100.0),
                Rect::new(300.0, 400.0, 100.0, 100.0),
                7.0,
            )
            .unwrap();
            assert!(close(diagonal.start.y, 107.0));
        }

        #[test]
        fn arrow_none_when_overlapping() {
            assert_eq!(
                arrow(
                    Rect::new(0.0, 0.0, 100.0, 100.0),
                    Rect::new(50.0, 0.0, 100.0, 100.0),
                    7.0
                ),
                None
            );
        }

        #[test]
        fn arrow_to_point_ends_on_point() {
            let path = arrow_to_point(
                Rect::new(0.0, 0.0, 100.0, 100.0),
                Point::new(300.0, 50.0),
                7.0,
            )
            .unwrap();
            assert!(close_pt(path.start, Point::new(107.0, 50.0)));
            assert_eq!(path.end, Point::new(300.0, 50.0));
            assert_eq!(
                arrow_to_point(
                    Rect::new(0.0, 0.0, 100.0, 100.0),
                    Point::new(60.0, 50.0),
                    7.0
                ),
                None
            );
        }

        #[test]
        fn areas_hold_cards_by_centre() {
            let mut area = card(CardKind::Area, 0.0, 0.0, 500.0, 400.0);
            area.title = Some("Hero".into());
            let inside = card(CardKind::Note, 300.0, 300.0, 260.0, 170.0); // centre 430,385
            let outside = card(CardKind::Note, 400.0, 350.0, 260.0, 170.0); // centre 530,435
            let board = Board {
                cards: vec![area.clone(), inside.clone(), outside],
                edges: vec![],
                ..Board::default()
            };
            let found = areas(&board);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].name, "Hero");
            assert_eq!(found[0].cards, vec![inside.id]);
        }
    }

    mod placement_tests {
        use super::*;

        #[test]
        fn placement_keeps_clear_spot() {
            let board = Board::default();
            let at = placement(&board, Rect::new(100.0, 80.0, 260.0, 170.0));
            assert_eq!(at, Point::new(100.0, 80.0));
        }

        #[test]
        fn placement_slides_down_past_cards() {
            let board = Board {
                cards: vec![
                    card(CardKind::Note, 40.0, 40.0, 260.0, 170.0),
                    card(CardKind::Note, 40.0, 250.0, 260.0, 100.0),
                ],
                edges: vec![],
                ..Board::default()
            };
            let at = placement(&board, Rect::new(40.0, 40.0, 260.0, 170.0));
            assert_eq!(at, Point::new(40.0, 390.0));
        }

        #[test]
        fn placement_ignores_floating_cards() {
            let board = Board {
                cards: vec![
                    card(CardKind::Ink, 40.0, 40.0, 500.0, 500.0),
                    card(CardKind::Shape, 40.0, 40.0, 500.0, 500.0),
                    card(CardKind::Area, 0.0, 0.0, 900.0, 900.0),
                ],
                edges: vec![],
                ..Board::default()
            };
            let at = placement(&board, Rect::new(40.0, 40.0, 260.0, 170.0));
            assert_eq!(at, Point::new(40.0, 40.0));
        }

        #[test]
        fn auto_placement_fills_rows() {
            let mut board = Board::default();
            for _ in 0..10 {
                let at = auto_placement(&board, (260.0, 170.0));
                board
                    .cards
                    .push(card(CardKind::Note, at.x, at.y, 260.0, 170.0));
            }
            assert_eq!(board.cards[0].rect().x, 40.0);
            assert_eq!(board.cards[1].x, 360.0);
            assert!(
                board
                    .cards
                    .iter()
                    .all(|c| c.x + c.w <= placement::ROW_LIMIT)
            );
            assert!(
                board.cards.iter().any(|c| c.y > 40.0),
                "wrapped to a new row"
            );
            assert_clear(&board);
        }

        #[test]
        fn sheet_codes() {
            assert_eq!(sheet_code(1, 0), "1A");
            assert_eq!(sheet_code(1, 1), "1B");
            assert_eq!(sheet_code(2, 0), "2A");
            assert_eq!(sheet_code(1, 25), "1Z");
            assert_eq!(sheet_code(1, 26), "1AA");
            assert_eq!(sheet_code(12, 27), "12AB");
        }

        #[test]
        fn next_sheet_number_reads_codes() {
            let mut board = Board::default();
            assert_eq!(next_sheet_number(&board), 1);
            for code in ["1A", "3B", "12C", "x"] {
                let mut c = card(CardKind::Artboard, 0.0, 0.0, 10.0, 10.0);
                c.code = Some(code.into());
                board.cards.push(c);
            }
            assert_eq!(next_sheet_number(&board), 13);
        }

        #[test]
        fn beside_goes_right_then_stacks() {
            let source = card(CardKind::Note, 40.0, 40.0, 260.0, 170.0);
            let mut board = Board {
                cards: vec![source.clone()],
                edges: vec![],
                ..Board::default()
            };
            let first = beside(&board, &source, (260.0, 170.0));
            assert_eq!(
                first,
                Point::new(40.0 + 260.0 + placement::LINKED_GAP, 40.0)
            );
            let reply = card(CardKind::Note, first.x, first.y, 260.0, 170.0);
            board
                .edges
                .push(Edge::new(source.id.clone(), reply.id.clone()));
            board.cards.push(reply);
            let second = beside(&board, &source, (260.0, 170.0));
            assert_eq!(second, Point::new(first.x, 40.0 + 170.0 + 40.0));
        }

        #[test]
        fn make_room_beside_shifts_blockers_down() {
            let source = card(CardKind::Note, 40.0, 40.0, 260.0, 170.0);
            let reply = card(CardKind::Note, 396.0, 40.0, 260.0, 170.0);
            let blocker = card(CardKind::Note, 396.0, 260.0, 260.0, 170.0);
            let mut board = Board {
                cards: vec![source.clone(), reply.clone(), blocker.clone()],
                edges: vec![Edge::new(source.id.clone(), reply.id.clone())],
                ..Board::default()
            };
            let at = make_room_beside(&mut board, &source.id, (260.0, 170.0)).unwrap();
            assert_eq!(at, Point::new(396.0, 250.0));
            // Shifted so it starts 40px under the new card: 250 + 170 + 40.
            assert_eq!(board.card(&blocker.id).unwrap().y, 460.0);
            assert!(make_room_beside(&mut board, "missing", (1.0, 1.0)).is_none());
        }

        #[test]
        fn artboard_frames() {
            assert_eq!(artboard_frame([1920, 1080]), (480.0, 270.0));
            assert_eq!(artboard_frame([390, 844]), (250.0, 540.0));
            assert_eq!(artboard_frame([0, 0]), (480.0, 480.0));
        }

        #[test]
        fn grid_positions_clear_of_board() {
            assert!(artboard_grid_positions(&Board::default(), 0, 1.0, 1.0, 4, 1.0).is_empty());
            let empty = artboard_grid_positions(&Board::default(), 5, 480.0, 270.0, 4, 64.0);
            assert_eq!(empty.len(), 5);
            assert_eq!(empty[0], Point::new(40.0, 40.0));
            assert_eq!(empty[3], Point::new(40.0 + 3.0 * 544.0, 40.0));
            assert_eq!(empty[4], Point::new(40.0, 40.0 + 334.0));
            let busy = Board {
                cards: vec![card(CardKind::Note, 600.0, 100.0, 260.0, 170.0)],
                edges: vec![],
                ..Board::default()
            };
            let spots = artboard_grid_positions(&busy, 2, 480.0, 270.0, 4, 64.0);
            for spot in spots {
                assert!(!intersects(
                    Rect::new(spot.x, spot.y, 480.0, 270.0),
                    busy.cards[0].rect()
                ));
            }
        }

        /// A note pinned to an element lands by that element, not a board away.
        #[test]
        fn a_pinned_note_goes_to_the_free_side_nearest_its_element() {
            let size = (260.0, 170.0);
            let host = card(CardKind::Artboard, 584.0, 40.0, 480.0, 300.0);
            let left = card(CardKind::Artboard, 40.0, 40.0, 480.0, 270.0);
            let right = card(CardKind::Artboard, 1128.0, 40.0, 250.0, 540.0);
            let headline = Rect::new(600.0, 70.0, 200.0, 60.0);

            // Alone on the board: the headline is at the left edge, so the note goes left.
            let mut board = Board {
                cards: vec![host.clone()],
                ..Board::default()
            };
            assert_eq!(
                near_part(&board, &host, headline, size),
                Some(Point::new(584.0 - 40.0 - 260.0, 70.0))
            );
            // In a row of artboards both sides are taken: under it, below the headline.
            board.cards.extend([left, right]);
            assert_eq!(
                near_part(&board, &host, headline, size),
                Some(Point::new(600.0, 380.0))
            );
            // Something at the right edge of the artboard keeps the note inside its width.
            let badge = Rect::new(1040.0, 300.0, 20.0, 20.0);
            assert_eq!(
                near_part(&board, &host, badge, size),
                Some(Point::new(1064.0 - 260.0, 380.0))
            );
            // Boxed in on every side: nowhere near, and the caller falls back.
            board.cards.extend([
                card(CardKind::Note, 584.0, 380.0, 480.0, 170.0),
                card(CardKind::Note, 584.0, -200.0, 480.0, 170.0),
            ]);
            assert_eq!(near_part(&board, &host, headline, size), None);
        }

        /// An agent writes its files one at a time, and they are of every size.
        #[test]
        fn artboards_arriving_one_at_a_time_fill_rows() {
            let mut board = Board::default();
            let sizes = [
                [1920, 1080],
                [1440, 900],
                [390, 844],
                [390, 844],
                [1920, 1080],
                [1080, 1350],
            ];
            for (i, viewport) in sizes.into_iter().enumerate() {
                board.sync_artboards(&[ArtboardEntry {
                    html_path: format!("/deck/{i}.html"),
                    title: None,
                    viewport: Some(viewport),
                    revision: None,
                    order: None,
                }]);
            }
            let at: Vec<(f64, f64)> = board.cards.iter().map(|c| (c.x, c.y)).collect();
            // Four across, each `ARTBOARD_GAP` after the one before, then a row under the
            // tallest of them.
            assert_eq!(
                at,
                [
                    (40.0, 40.0),
                    (584.0, 40.0),
                    (1128.0, 40.0),
                    (1442.0, 40.0),
                    (40.0, 644.0),
                    (584.0, 644.0),
                ]
            );

            // A note in the way of the next place sends the artboard to a new row.
            board
                .cards
                .push(card(CardKind::Note, 1100.0, 700.0, 260.0, 170.0));
            let spot = artboard_row_position(&board, (480.0, 270.0), 4, 64.0);
            assert_eq!(spot, Point::new(40.0, 644.0 + 540.0 + 64.0));
            // And a board with no artboards starts where any card would.
            let notes = Board {
                cards: vec![card(CardKind::Note, 600.0, 100.0, 260.0, 170.0)],
                ..Board::default()
            };
            assert_eq!(
                artboard_row_position(&notes, (480.0, 270.0), 4, 64.0),
                Point::new(40.0, 40.0)
            );
        }
    }

    mod mention_tests {
        use super::*;

        #[test]
        fn tags_from_title_and_text() {
            let mut note = tagged_note("@agent tighten copy, cc @Bob and @bob-2. email@x.io");
            note.title = Some("For @Bob".into());
            assert_eq!(tag_names(&note), vec!["Bob", "agent", "bob-2", "x"]);
            let long = tagged_note("@abcdefghijklmnopqrstuvwxyz0123");
            assert_eq!(tag_names(&long), vec!["abcdefghijklmnopqrstuvwx"]);
            assert!(tag_names(&tagged_note("@1abc @_x no tags")).is_empty());
        }

        /// What a note holds between being pinned to an element and being written.
        #[test]
        fn a_tag_with_nothing_after_it_is_not_a_mention_yet() {
            let mut board = Board::default();
            board.cards.push(tagged_note("@agent "));
            board.cards.push(tagged_note("@Opus @agent\n"));
            assert!(extract_mentions(&board, None, true).is_empty());
            assert!(claim_open_mentions(&mut board, "opus").is_empty());
            assert_eq!(board.cards[0].picked, None, "nothing was picked up");

            board.cards[0].text = Some("@agent make this two lines".into());
            let found = claim_open_mentions(&mut board, "opus");
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].text, "@agent make this two lines");

            // A title counts as saying something.
            board.cards[1].title = Some("Tighten the cover".into());
            assert_eq!(extract_mentions(&board, Some("opus"), false).len(), 3);
            assert!(only_tags("") && only_tags(" @a @b ") && !only_tags("@a fix"));
        }

        #[test]
        fn only_notes_and_ideas_carry_tags() {
            let mut artboard = card(CardKind::Artboard, 0.0, 0.0, 480.0, 270.0);
            artboard.text = Some("@agent".into());
            let mut idea = card(CardKind::Idea, 0.0, 0.0, 260.0, 170.0);
            idea.text = Some("@agent try a darker hero".into());
            let board = Board {
                cards: vec![artboard, idea.clone()],
                edges: vec![],
                ..Board::default()
            };
            let found = extract_mentions(&board, None, false);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].card_id, idea.id);
        }

        #[test]
        fn named_tags_reach_only_that_agent() {
            let note = tagged_note("@Claude check the grid");
            let board = Board {
                cards: vec![note],
                edges: vec![],
                ..Board::default()
            };
            assert_eq!(extract_mentions(&board, Some("claude"), false).len(), 1);
            assert!(extract_mentions(&board, Some("codex"), false).is_empty());
            assert_eq!(extract_mentions(&board, None, false).len(), 1);
        }

        #[test]
        fn about_area_and_pin() {
            let mut area = card(CardKind::Area, -100.0, -100.0, 1000.0, 1000.0);
            area.title = Some("Landing".into());
            let mut artboard = card(CardKind::Artboard, 400.0, 0.0, 480.0, 270.0);
            artboard.code = Some("1A".into());
            let other = card(CardKind::Note, 0.0, 400.0, 260.0, 170.0);
            let pinned_to = card(CardKind::Artboard, 5000.0, 0.0, 480.0, 270.0);
            let mut note = tagged_note("@agent make it pop");
            note.pin = Some(ElementPin {
                artboard_id: pinned_to.id.clone(),
                file: "01.html".into(),
                selector: "h1".into(),
                tag: "h1".into(),
                line: 3,
                byte_span: ByteSpan::new(10, 40),
                text_span: None,
                rect: Rect::new(0.0, 0.0, 100.0, 40.0),
            });
            let board = Board {
                edges: vec![
                    Edge::new(note.id.clone(), artboard.id.clone()),
                    Edge::new(other.id.clone(), note.id.clone()),
                ],
                cards: vec![area, artboard.clone(), other, pinned_to.clone(), note],
                ..Board::default()
            };
            let found = extract_mentions(&board, None, false);
            assert_eq!(found.len(), 1);
            let ids: Vec<&str> = found[0].about.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(ids, vec![artboard.id.as_str(), pinned_to.id.as_str()]);
            assert_eq!(found[0].about[0].code.as_deref(), Some("1A"));
            assert_eq!(found[0].area.as_deref(), Some("Landing"));
            assert!(found[0].pin.is_some());
        }

        #[test]
        fn single_claim_locking() {
            let note = tagged_note("@agent fix the hero spacing");
            let id = note.id.clone();
            let mut board = Board {
                cards: vec![note],
                edges: vec![],
                ..Board::default()
            };
            let alice = claim_open_mentions(&mut board, "alice");
            assert_eq!(alice.len(), 1);
            assert_eq!(alice[0].picked_by.as_deref(), Some("alice"));
            assert_eq!(board.card(&id).unwrap().picked.as_deref(), Some("alice"));
            // Bob never sees, and can never take, alice's @agent tag.
            assert!(claim_open_mentions(&mut board, "bob").is_empty());
            assert_eq!(board.card(&id).unwrap().picked.as_deref(), Some("alice"));
            // Alice reading again keeps it (case-insensitively).
            assert_eq!(claim_open_mentions(&mut board, "ALICE").len(), 1);
            // Bob cannot answer it either.
            let err = mark_answered(&mut board, &id, "bob").unwrap_err();
            assert!(err.to_string().contains("alice already picked up"));
        }

        #[test]
        fn mark_answered_flow() {
            let note = tagged_note("@agent and @Bob please review");
            let id = note.id.clone();
            let mut board = Board {
                cards: vec![note, tagged_note("nothing here")],
                edges: vec![],
                ..Board::default()
            };
            let plain = board.cards[1].id.clone();
            assert!(matches!(
                mark_answered(&mut board, &plain, "bob"),
                Err(ModelError::Mention(_))
            ));
            let done = mark_answered(&mut board, &id, "bob").unwrap();
            assert_eq!(done.picked.as_deref(), Some("bob"));
            assert_eq!(done.answered, vec!["agent".to_string(), "Bob".to_string()]);
            let again = mark_answered(&mut board, &id, "bob").unwrap_err();
            assert!(again.to_string().contains("already answered"));
            assert!(extract_mentions(&board, None, false).is_empty());
            let all = extract_mentions(&board, None, true);
            assert_eq!(all.len(), 2);
            assert!(all.iter().all(|m| m.done));
            assert!(matches!(
                mark_answered(&mut board, "nope", "bob"),
                Err(ModelError::CardNotFound { .. })
            ));
        }
    }

    mod store_tests {
        use super::*;
        use std::sync::{Arc, Mutex};

        #[test]
        fn safe_names() {
            assert_eq!(safe_name("deck_v2-final").unwrap(), "deck_v2-final");
            for bad in ["", "../etc", "a b", "x/y", "naïve"] {
                assert!(matches!(safe_name(bad), Err(ModelError::InvalidName(_))));
            }
            let root = TempRoot::new();
            assert!(root.store().get("../escape").is_err());
        }

        #[test]
        fn atomic_save_and_reload() {
            let root = TempRoot::new();
            let store = root.store();
            assert_eq!(store.get("deck").unwrap(), Board::default());
            let mut board = Board::default();
            let mut artboard = card(CardKind::Artboard, 40.0, 40.0, 480.0, 270.0);
            artboard.html_path = Some("slides/01.html".into());
            board.cards.push(artboard);
            store.save("deck", &board).unwrap();
            assert_eq!(store.get("deck").unwrap(), board);
            let dir = store.project_dir("deck").unwrap();
            let files: Vec<String> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(files, vec!["board.json".to_string()], "no .tmp left behind");
            let text = fs::read_to_string(store.board_path("deck").unwrap()).unwrap();
            assert!(text.contains("\"htmlPath\": \"slides/01.html\""));
            let media = store.media_dir("deck").unwrap();
            assert!(media.is_dir() && media.ends_with("projects/deck/media"));
        }

        #[test]
        fn a_save_that_loses_many_cards_keeps_the_board_it_replaces() {
            let root = TempRoot::new();
            let store = root.store();
            let mut board = Board::default();
            for i in 0..5 {
                board.cards.push(card(
                    CardKind::Note,
                    f64::from(i) * 300.0,
                    0.0,
                    260.0,
                    140.0,
                ));
            }
            store.save("deck", &board).unwrap();
            assert!(store.snapshots("deck").unwrap().is_empty());

            // Losing one card of five is an ordinary edit: no snapshot.
            let first = board.cards[0].id.clone();
            store.delete_cards("deck", &[first], None).unwrap();
            assert!(store.snapshots("deck").unwrap().is_empty());

            // Losing the other four at once keeps the board as it was just before.
            let four_left = store.get("deck").unwrap();
            store
                .delete_cards("deck", &[], Some(CardKind::Note))
                .unwrap();
            assert!(store.get("deck").unwrap().cards.is_empty());
            let snapshots = store.snapshots("deck").unwrap();
            assert_eq!(snapshots.len(), 1);
            let kept: Board =
                serde_json::from_str(&fs::read_to_string(&snapshots[0]).unwrap()).unwrap();
            assert_eq!(kept, four_left);

            // The snapshot is what board.restore needs to put everything back.
            store
                .restore("deck", kept.cards, kept.edges, false, &[])
                .unwrap();
            assert_eq!(store.get("deck").unwrap().cards.len(), 4);

            // Only the newest snapshots are kept.
            for _ in 0..(SNAPSHOTS_KEPT + 3) {
                store.save("deck", &four_left).unwrap();
                store.save("deck", &Board::default()).unwrap();
            }
            assert_eq!(store.snapshots("deck").unwrap().len(), SNAPSHOTS_KEPT);
        }

        #[cfg(unix)]
        #[test]
        fn an_unreadable_board_names_the_file() {
            use std::os::unix::fs::PermissionsExt;
            let root = TempRoot::new();
            let store = root.store();
            store.save("deck", &Board::default()).unwrap();
            let file = store.board_path("deck").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read_to_string(&file).is_ok() {
                return; // running as root: nothing is unreadable
            }
            let error = store.get("deck").unwrap_err();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            match &error {
                ModelError::IoAt { path, source } => {
                    assert_eq!(path, &file);
                    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
                }
                other => panic!("expected IoAt, got {other:?}"),
            }
            assert!(error.to_string().contains("board.json"));
        }

        #[test]
        fn corrupt_board_is_an_error() {
            let root = TempRoot::new();
            let store = root.store();
            let path = store.board_path("deck").unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{ not json").unwrap();
            assert!(matches!(store.get("deck"), Err(ModelError::Json(_))));
            // A failed operation must not overwrite the file.
            assert!(
                store
                    .add_card("deck", CardAddInput::new(CardKind::Note), None)
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
        }

        #[test]
        fn concurrent_adds_are_never_lost() {
            let root = TempRoot::new();
            let store = Arc::new(root.store());
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let store = Arc::clone(&store);
                    std::thread::spawn(move || {
                        for _ in 0..5 {
                            let agent = format!("agent-{i}");
                            store
                                .add_card(
                                    "deck",
                                    CardAddInput::new(CardKind::Note).with_text("hi"),
                                    Some(&agent),
                                )
                                .unwrap();
                        }
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
            let board = store.get("deck").unwrap();
            assert_eq!(board.cards.len(), 40);
            assert_clear(&board);
        }

        #[test]
        fn listener_sees_saves_and_skips_no_ops() {
            let root = TempRoot::new();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&seen);
            let store = Store::new(root.0.clone()).on_change(move |project, board| {
                log.lock()
                    .unwrap()
                    .push((project.to_string(), board.cards.len()));
            });
            store
                .add_card("deck", CardAddInput::new(CardKind::Note), None)
                .unwrap();
            store.delete_cards("deck", &[], None).unwrap();
            assert!(!store.disconnect("deck", "missing").unwrap());
            assert_eq!(*seen.lock().unwrap(), vec![("deck".to_string(), 1)]);
        }

        #[test]
        fn add_card_placement_modes() {
            let mut board = Board::default();
            let a = board
                .add_card(CardAddInput::new(CardKind::Note), Some("claude"))
                .unwrap();
            assert_eq!((a.x, a.y, a.w, a.h), (40.0, 40.0, 260.0, 170.0));
            assert_eq!(a.updated_by.as_deref(), Some("claude"));
            let b = board
                .add_card(CardAddInput::new(CardKind::Idea), None)
                .unwrap();
            assert_eq!((b.x, b.y), (360.0, 40.0));
            // A position alone slides clear.
            let c = board
                .add_card(CardAddInput::new(CardKind::Note).at(40.0, 40.0), None)
                .unwrap();
            assert_eq!((c.x, c.y), (40.0, 250.0));
            // Exact and floating cards stay put.
            let d = board
                .add_card(
                    CardAddInput::new(CardKind::Note).at(40.0, 40.0).exact(),
                    None,
                )
                .unwrap();
            assert_eq!((d.x, d.y), (40.0, 40.0));
            let mut ink = CardAddInput::new(CardKind::Ink).at(50.0, 60.0);
            ink.points = Some(vec![0.0, 0.0, 120.0, 30.0, 80.0, 90.0]);
            let ink = board.add_card(ink, None).unwrap();
            assert_eq!((ink.x, ink.y, ink.w, ink.h), (50.0, 60.0, 120.0, 90.0));
            let mut art = CardAddInput::new(CardKind::Artboard);
            art.viewport = Some([390, 844]);
            let art = board.add_card(art, None).unwrap();
            assert_eq!((art.w, art.h), (250.0, 540.0));
            assert!(matches!(
                board.add_card(CardAddInput::new(CardKind::Note).after("nope"), None),
                Err(ModelError::CardNotFound { .. })
            ));
        }

        #[test]
        fn an_artboard_answers_to_its_file_name() {
            let mut board = Board::default();
            let mut add = |code: &str, path: &str| {
                let mut art = CardAddInput::new(CardKind::Artboard);
                art.code = Some(code.to_owned());
                art.html_path = Some(path.to_owned());
                board.add_card(art, None).unwrap()
            };
            let landing = add("1A", "/work/tide/02-landing.html");
            let cover_a = add("1B", "/work/tide/a/cover.html");
            add("1C", "/work/tide/b/cover.html");
            let code = landing.code.clone().unwrap();

            // By code, by id, and by the file in every way an agent might write it.
            for name in [
                code.as_str(),
                landing.id.as_str(),
                "02-landing.html",
                " 02-landing.html ",
                "tide/02-landing.html",
                "/work/tide/02-landing.html",
            ] {
                assert_eq!(board.find_card(name).unwrap().id, landing.id, "{name}");
            }
            // Two artboards are `cover.html`: the bare name picks neither, a longer one does.
            assert!(board.find_card("cover.html").is_err());
            assert_eq!(board.find_card("a/cover.html").unwrap().id, cover_a.id);
            // Part of a file name is not that file.
            assert!(board.find_card("landing.html").is_err());

            // The error names what would have worked.
            let error = board.find_card("03-nope.html").unwrap_err().to_string();
            assert!(error.contains("03-nope.html"), "{error}");
            assert!(
                error.contains(&format!("{code} (02-landing.html)")),
                "{error}"
            );
            let empty = Board::default().find_card("1A").unwrap_err().to_string();
            assert!(empty.contains("no cards with a code yet"), "{empty}");
        }

        #[test]
        fn replies_sit_beside_and_stack() {
            let mut board = Board::default();
            let mut source = CardAddInput::new(CardKind::Note).with_text("@agent ?");
            source.code = Some("1A".into());
            let source = board.add_card(source, None).unwrap();
            let r1 = board
                .add_card(CardAddInput::new(CardKind::Note).after("1a"), None)
                .unwrap();
            let r2 = board
                .add_card(CardAddInput::new(CardKind::Note).after(&source.id), None)
                .unwrap();
            assert_eq!((r1.x, r1.y), (source.x + source.w + 96.0, source.y));
            assert_eq!((r2.x, r2.y), (r1.x, r1.y + r1.h + 40.0));
            assert_eq!(board.edges.len(), 2);
            assert!(board.edges.iter().all(|e| e.from == source.id));
            assert_clear(&board);
        }

        #[test]
        fn find_by_code_and_area_by_name() {
            let mut board = Board::default();
            let mut c = card(CardKind::Artboard, 0.0, 0.0, 10.0, 10.0);
            c.code = Some("2B".into());
            let mut area = card(CardKind::Area, 0.0, 0.0, 10.0, 10.0);
            area.title = Some("  Hero Ideas ".into());
            board.cards.extend([c.clone(), area.clone()]);
            assert_eq!(find_card(&board, "2b").unwrap().id, c.id);
            assert_eq!(find_card(&board, &c.id).unwrap().id, c.id);
            assert!(matches!(
                find_card(&board, "9Z"),
                Err(ModelError::CardNotFound { .. })
            ));
            assert_eq!(find_area(&board, "hero ideas").unwrap().id, area.id);
            assert_eq!(find_area(&board, &area.id).unwrap().id, area.id);
            let err = find_area(&board, "Footer").unwrap_err();
            assert!(err.to_string().contains("Its areas:   Hero Ideas"));
            assert!(
                find_area(&Board::default(), "x")
                    .unwrap_err()
                    .to_string()
                    .contains("no areas yet")
            );
        }

        #[test]
        fn area_auto_grows_and_pushes_neighbours() {
            let root = TempRoot::new();
            let store = root.store();
            let mut area = card(CardKind::Area, 0.0, 0.0, 400.0, 300.0);
            area.title = Some("Ideas".into());
            let below = card(CardKind::Note, 0.0, 400.0, 260.0, 170.0);
            let right = card(CardKind::Note, 500.0, 0.0, 260.0, 170.0);
            store
                .save(
                    "deck",
                    &Board {
                        cards: vec![area.clone(), below.clone(), right.clone()],
                        edges: vec![],
                        ..Board::default()
                    },
                )
                .unwrap();
            let mut added = Vec::new();
            for _ in 0..3 {
                let input = CardAddInput::new(CardKind::Note).in_area("ideas");
                added.push(store.add_card("deck", input, None).unwrap());
            }
            assert_eq!((added[0].x, added[0].y), (32.0, 32.0));
            assert_eq!((added[1].x, added[1].y), (32.0, 242.0));
            assert_eq!((added[2].x, added[2].y), (32.0, 452.0));
            let board = store.get("deck").unwrap();
            let grown = board.card(&area.id).unwrap();
            assert_eq!((grown.w, grown.h), (400.0, 654.0));
            let info = areas(&board);
            for card in &added {
                assert!(info[0].cards.contains(&card.id));
            }
            let pushed = board.card(&below.id).unwrap();
            assert_eq!(pushed.y, 400.0 + 354.0);
            assert!(pushed.y >= grown.y + grown.h);
            assert_eq!(board.card(&right.id).unwrap().rect(), right.rect());
            assert_clear(&board);
        }

        #[test]
        fn room_grows_sideways_for_wide_boxes() {
            let mut area = card(CardKind::Area, 0.0, 0.0, 400.0, 300.0);
            area.title = Some("Wide".into());
            let right = card(CardKind::Note, 500.0, 50.0, 260.0, 170.0);
            let mut board = Board {
                cards: vec![area.clone(), right.clone()],
                edges: vec![],
                ..Board::default()
            };
            let at = board.room("Wide", (600.0, 100.0)).unwrap();
            assert_eq!(at, Point::new(32.0, 32.0));
            let grown = board.card(&area.id).unwrap();
            assert_eq!(grown.w, 664.0);
            assert_eq!(board.card(&right.id).unwrap().x, 500.0 + 264.0);
            assert!(matches!(
                board.room("Missing", (1.0, 1.0)),
                Err(ModelError::AreaNotFound { .. })
            ));
        }

        #[test]
        fn update_card_patches_fields() {
            let root = TempRoot::new();
            let store = root.store();
            let mut input = CardAddInput::new(CardKind::Artboard);
            input.code = Some("1A".into());
            let art = store.add_card("deck", input, None).unwrap();
            let patch = CardUpdate {
                id: "1a".into(),
                title: Some("Cover".into()),
                viewport: Some([1080, 1080]),
                revision: Some("abc".into()),
                ..CardUpdate::default()
            };
            let updated = store.update_card("deck", patch, Some("codex")).unwrap();
            assert_eq!(updated.id, art.id);
            assert_eq!(updated.title.as_deref(), Some("Cover"));
            assert_eq!(
                (updated.x, updated.y, updated.w, updated.h),
                (art.x, art.y, 480.0, 480.0)
            );
            assert_eq!(updated.updated_by.as_deref(), Some("codex"));
            assert_eq!(store.get("deck").unwrap().cards[0], updated);
            let moved = store
                .update_card(
                    "deck",
                    CardUpdate {
                        id: art.id.clone(),
                        x: Some(900.0),
                        ..CardUpdate::default()
                    },
                    None,
                )
                .unwrap();
            assert_eq!(moved.x, 900.0);
            assert_eq!(moved.updated_by.as_deref(), Some("codex"));
            assert!(matches!(
                store.update_card("deck", CardUpdate::default(), None),
                Err(ModelError::CardNotFound { .. })
            ));
        }

        #[test]
        fn connect_disconnect_and_delete() {
            let root = TempRoot::new();
            let store = root.store();
            let mut a = CardAddInput::new(CardKind::Note);
            a.code = Some("1A".into());
            let a = store.add_card("deck", a, None).unwrap();
            let b = store
                .add_card(
                    "deck",
                    CardAddInput::new(CardKind::Shape).at(0.0, 600.0),
                    None,
                )
                .unwrap();
            let area = store
                .add_card(
                    "deck",
                    CardAddInput::new(CardKind::Area)
                        .at(0.0, 900.0)
                        .titled("Zone"),
                    None,
                )
                .unwrap();
            let edge = store.connect("deck", "1a", &b.id).unwrap();
            assert_eq!(
                (edge.from.as_str(), edge.to.as_str()),
                (a.id.as_str(), b.id.as_str())
            );
            assert_eq!(
                store.connect("deck", &a.id, &b.id).unwrap(),
                edge,
                "idempotent"
            );
            assert!(matches!(
                store.connect("deck", &a.id, "1A"),
                Err(ModelError::SelfLoop)
            ));
            assert!(matches!(
                store.connect("deck", &a.id, &area.id),
                Err(ModelError::InvalidEdge(_))
            ));
            assert_eq!(store.get("deck").unwrap().edges.len(), 1);
            assert!(store.disconnect("deck", &edge.id).unwrap());
            assert!(!store.disconnect("deck", &edge.id).unwrap());
            store.connect("deck", &a.id, &b.id).unwrap();
            // Kind filter with no ids deletes every card of that kind.
            let gone = store
                .delete_cards("deck", &[], Some(CardKind::Area))
                .unwrap();
            assert_eq!(gone, vec![area.id.clone()]);
            // Ids (or codes) that are not of the kind stay.
            let kept = store
                .delete_cards("deck", &["1A".into()], Some(CardKind::Shape))
                .unwrap();
            assert!(kept.is_empty());
            let gone = store
                .delete_cards("deck", &["1a".into(), "unknown".into()], None)
                .unwrap();
            assert_eq!(gone, vec![a.id.clone()]);
            let board = store.get("deck").unwrap();
            assert_eq!(board.cards.len(), 1);
            assert!(board.edges.is_empty(), "arrows leave with their cards");
            assert!(store.delete_cards("deck", &[], None).unwrap().is_empty());
        }

        #[test]
        fn restore_brings_back_cards_and_edges() {
            let mut board = Board::default();
            let a = board
                .add_card(CardAddInput::new(CardKind::Note), None)
                .unwrap();
            let b = board
                .add_card(CardAddInput::new(CardKind::Note), None)
                .unwrap();
            let edge = board.connect(&a.id, &b.id).unwrap();
            let snapshot = board.clone();
            board.delete_cards(&[a.id.clone(), b.id.clone()], None);
            assert!(board.cards.is_empty() && board.edges.is_empty());
            // Edges listed before their cards still land once the cards are back.
            let restored = board.restore(
                snapshot.cards.clone(),
                vec![edge.clone(), Edge::new(a.id.clone(), "ghost")],
                false,
                &[],
            );
            assert_eq!(restored.cards.len(), 2);
            assert_eq!(restored.edges, vec![edge.clone()]);
            assert_eq!(board, snapshot);
            // Without replace, existing cards are kept as they are.
            let mut changed = a.clone();
            changed.title = Some("Changed".into());
            let none = board.restore(vec![changed.clone()], vec![], false, &[]);
            assert!(none.cards.is_empty());
            assert_eq!(board.card(&a.id).unwrap().title, None);
            let replaced =
                board.restore(vec![changed], vec![], true, std::slice::from_ref(&edge.id));
            assert_eq!(replaced.cards.len(), 1);
            assert_eq!(board.card(&a.id).unwrap().title.as_deref(), Some("Changed"));
            assert!(board.edges.is_empty(), "unlinked");
            assert_eq!(board.cards.len(), 2);
        }

        #[test]
        fn draw_sketch_section_with_arrows() {
            let root = TempRoot::new();
            let store = root.store();
            let mut target = CardAddInput::new(CardKind::Artboard);
            target.code = Some("1A".into());
            let target = store.add_card("deck", target, None).unwrap();
            let input: DrawInput = serde_json::from_value(serde_json::json!({
                "section": "Flow",
                "items": [
                    {"shape": "rect", "label": "Start", "x": 0, "y": 0, "w": 200, "h": 100, "ref": "s"},
                    {"shape": "diamond", "label": "Ok?", "x": 300, "y": 0, "w": 160, "h": 100, "color": "blue", "ref": "d"},
                    {"note": "Explain the branch", "x": 0, "y": 200, "ref": "n"},
                    {"arrow": ["s", "d"]},
                    {"arrow": ["d", "1a"]},
                    {"arrow": ["s", "d"]}
                ]
            }))
            .unwrap();
            let result = store.draw_sketch("deck", input, Some("claude")).unwrap();
            assert_eq!(result.cards.len(), 4);
            let area = &result.cards[0];
            assert_eq!(area.kind, CardKind::Area);
            assert_eq!(area.title.as_deref(), Some("Flow"));
            assert_eq!((area.w, area.h), (460.0 + 64.0, 370.0 + 64.0));
            assert_eq!(result.edges.len(), 2, "duplicate arrow folded");
            assert_eq!(result.edges[1].to, target.id);
            let board = store.get("deck").unwrap();
            let info = areas(&board);
            for card in &result.cards[1..] {
                assert!(info[0].cards.contains(&card.id));
                assert_eq!(card.updated_by.as_deref(), Some("claude"));
            }
            let shape = &result.cards[1];
            assert_eq!(shape.figure, Some(Figure::Rect));
            assert_eq!((shape.x - area.x, shape.y - area.y), (32.0, 32.0));
            assert!(
                area.y >= target.y + target.h,
                "sketch went clear of the artboard"
            );
            // Shapes and notes in the sketch keep their relative layout.
            assert_eq!(result.cards[2].x - shape.x, 300.0);
            assert_eq!(result.cards[3].y - shape.y, 200.0);
        }

        #[test]
        fn draw_sketch_validation() {
            let mut board = Board::default();
            let area = board
                .add_card(
                    CardAddInput::new(CardKind::Area)
                        .at(0.0, 0.0)
                        .sized(800.0, 600.0)
                        .titled("A"),
                    None,
                )
                .unwrap();
            let both = DrawInput {
                section: Some("x".into()),
                in_area: Some("A".into()),
                ..DrawInput::default()
            };
            assert!(matches!(
                board.draw_sketch(both, None),
                Err(ModelError::InvalidInput(_))
            ));
            let dup: DrawInput = serde_json::from_value(serde_json::json!({
                "items": [
                    {"note": "a", "x": 0, "y": 0, "ref": "r"},
                    {"note": "b", "x": 0, "y": 0, "ref": "r"}
                ]
            }))
            .unwrap();
            assert!(board.draw_sketch(dup, None).is_err());
            let to_area: DrawInput = serde_json::from_value(serde_json::json!({
                "items": [{"note": "a", "x": 0, "y": 0, "ref": "r"}, {"arrow": ["r", area.id]}]
            }))
            .unwrap();
            assert!(matches!(
                board.draw_sketch(to_area, None),
                Err(ModelError::InvalidEdge(_))
            ));
            assert_eq!(board.cards.len(), 1, "failed sketches add nothing");
            // Drawing into an existing area lands inside it.
            let inside: DrawInput = serde_json::from_value(serde_json::json!({
                "in": "a",
                "items": [{"note": "a", "x": 0, "y": 0}, {"shape": "star", "x": 300, "y": 0}]
            }))
            .unwrap();
            let drawn = board.draw_sketch(inside, None).unwrap();
            assert_eq!(drawn.cards.len(), 2);
            assert_eq!((drawn.cards[0].x, drawn.cards[0].y), (32.0, 32.0));
            let info = areas(&board);
            assert!(drawn.cards.iter().all(|c| info[0].cards.contains(&c.id)));
        }

        #[test]
        fn sync_artboards_is_idempotent_and_respects_user_layout() {
            let root = TempRoot::new();
            let store = root.store();
            let mut note = CardAddInput::new(CardKind::Note).at(40.0, 40.0).exact();
            note.code = Some("3A".into());
            store.add_card("deck", note, None).unwrap();
            let entries = vec![
                ArtboardEntry::new("slides/01-cover.html"),
                ArtboardEntry {
                    title: Some("Overview".into()),
                    order: Some(2),
                    ..ArtboardEntry::new("slides/02-overview.html")
                },
                ArtboardEntry {
                    viewport: Some([390, 844]),
                    ..ArtboardEntry::new("slides/03-phone.html")
                },
            ];
            let first = store.sync_artboards("deck", &entries).unwrap();
            assert_eq!(first.len(), 3);
            let codes: Vec<&str> = first.iter().filter_map(|c| c.code.as_deref()).collect();
            assert_eq!(codes, vec!["4A", "4B", "4C"]);
            assert_eq!(first[0].title.as_deref(), Some("01-cover"));
            assert_eq!(first[1].title.as_deref(), Some("Overview"));
            assert_eq!(first[1].order, Some(2));
            assert_eq!((first[2].w, first[2].h), (250.0, 540.0));
            assert!(first.iter().all(|c| c.kind == CardKind::Artboard));
            assert!(first[0].group.is_some() && first[0].group == first[2].group);
            assert_clear(&store.get("deck").unwrap());

            // The person drags one artboard and renames another.
            store
                .update_card(
                    "deck",
                    CardUpdate {
                        id: "4B".into(),
                        x: Some(3000.0),
                        y: Some(2000.0),
                        ..CardUpdate::default()
                    },
                    None,
                )
                .unwrap();
            store
                .update_card(
                    "deck",
                    CardUpdate {
                        id: "4A".into(),
                        title: Some("My cover".into()),
                        ..CardUpdate::default()
                    },
                    None,
                )
                .unwrap();

            // Same files plus a new one, with a fresh revision for 02.
            let mut next = entries.clone();
            next[1].revision = Some("rev-2".into());
            next.push(ArtboardEntry::new("slides/04-end.html"));
            next.push(ArtboardEntry::new("slides/04-end.html"));
            let second = store.sync_artboards("deck", &next).unwrap();
            assert_eq!(second.len(), 4, "duplicate paths collapse");
            assert_eq!(second[0].id, first[0].id);
            assert_eq!(second[0].title.as_deref(), Some("My cover"));
            assert_eq!((second[1].x, second[1].y), (3000.0, 2000.0));
            assert_eq!(second[1].revision.as_deref(), Some("rev-2"));
            assert_eq!(second[3].code.as_deref(), Some("5A"));
            assert_eq!(second[3].group, None);
            let board = store.get("deck").unwrap();
            assert_eq!(
                board
                    .cards
                    .iter()
                    .filter(|c| c.kind == CardKind::Artboard)
                    .count(),
                4
            );
            assert_clear(&board);

            // Nothing changed: nothing is written.
            let path = store.board_path("deck").unwrap();
            let before = fs::read_to_string(&path).unwrap();
            let third = store.sync_artboards("deck", &next).unwrap();
            assert_eq!(third, second);
            assert_eq!(fs::read_to_string(&path).unwrap(), before);
            assert_eq!(store.get("deck").unwrap(), board);
        }

        #[test]
        fn sync_artboards_viewport_change_keeps_position() {
            let mut board = Board::default();
            let made = board.sync_artboards(&[ArtboardEntry::new("a.html")]);
            let before = made[0].clone();
            let after = board.sync_artboards(&[ArtboardEntry {
                viewport: Some([1080, 1080]),
                ..ArtboardEntry::new("a.html")
            }]);
            assert_eq!(
                (after[0].x, after[0].y, after[0].w),
                (before.x, before.y, before.w)
            );
            assert_eq!(after[0].h, 480.0);
            assert_eq!(after[0].viewport, Some([1080, 1080]));
        }

        #[test]
        fn sync_artboards_respects_exclusions_until_reopened_or_restored() {
            // Existing board.json without excludedArtboards deserializes, and empty omits it.
            let legacy: Board = serde_json::from_str(r#"{"cards":[],"edges":[]}"#).unwrap();
            assert!(legacy.excluded_artboards.is_empty());
            assert!(
                !serde_json::to_string(&legacy)
                    .unwrap()
                    .contains("excludedArtboards")
            );

            let root = TempRoot::new();
            let store = root.store();
            let initial = vec![ArtboardEntry::new("A.html"), ArtboardEntry::new("B.html")];
            let cards = store.sync_artboards("deck", &initial).unwrap();
            assert_eq!(cards.len(), 2);
            let card_b = cards[1].clone();

            // Deleting B keeps it out across rescan when C is added.
            store
                .delete_cards("deck", &[card_b.id.clone()], None)
                .unwrap();
            let after_del = store.get("deck").unwrap();
            assert!(after_del.is_artboard_excluded("B.html"));

            let with_c = vec![
                ArtboardEntry::new("A.html"),
                ArtboardEntry::new("B.html"),
                ArtboardEntry::new("C.html"),
            ];
            let synced = store.sync_artboards("deck", &with_c).unwrap();
            let paths: Vec<&str> = synced
                .iter()
                .filter_map(|c| c.html_path.as_deref())
                .collect();
            assert_eq!(paths, ["A.html", "C.html"]);
            assert_eq!(synced[1].code.as_deref(), Some("2A"));

            // Re-running sync with the same entries is a no-op (no write, B stays excluded).
            let board_path = store.board_path("deck").unwrap();
            let raw = fs::read_to_string(&board_path).unwrap();
            assert!(raw.contains("excludedArtboards"));
            let again = store.sync_artboards("deck", &with_c).unwrap();
            assert_eq!(again, synced);
            assert_eq!(fs::read_to_string(&board_path).unwrap(), raw);

            // Deleting one of two duplicate cards pointing to A.html does NOT exclude A.html.
            let mut dup = CardAddInput::new(CardKind::Artboard);
            dup.html_path = Some("A.html".into());
            let dup_card = store.add_card("deck", dup, None).unwrap();
            store.delete_cards("deck", &[dup_card.id], None).unwrap();
            assert!(!store.get("deck").unwrap().is_artboard_excluded("A.html"));

            // Explicitly restoring B clears its exclusion.
            store
                .restore("deck", vec![card_b.clone()], Vec::new(), false, &[])
                .unwrap();
            assert!(!store.get("deck").unwrap().is_artboard_excluded("B.html"));
            assert_eq!(store.sync_artboards("deck", &with_c).unwrap().len(), 3);

            // Deleting B again and adding via add_card or repointing via update_card also clears it.
            store.delete_cards("deck", &[card_b.id], None).unwrap();
            assert!(store.get("deck").unwrap().is_artboard_excluded("B.html"));
            let mut reopen = CardAddInput::new(CardKind::Artboard);
            reopen.html_path = Some("B.html".into());
            let reopened = store.add_card("deck", reopen, None).unwrap();
            assert!(!store.get("deck").unwrap().is_artboard_excluded("B.html"));

            store.delete_cards("deck", &[reopened.id], None).unwrap();
            assert!(store.get("deck").unwrap().is_artboard_excluded("B.html"));
            store
                .update_card(
                    "deck",
                    CardUpdate {
                        id: synced[1].id.clone(),
                        html_path: Some("B.html".into()),
                        ..CardUpdate::default()
                    },
                    None,
                )
                .unwrap();
            assert!(!store.get("deck").unwrap().is_artboard_excluded("B.html"));
        }

        #[test]
        fn a_reply_stays_by_its_note_when_the_place_right_of_it_is_taken() {
            let root = TempRoot::new();
            let store = root.store();
            let at = |x: f64, y: f64, w: f64, h: f64| CardAddInput {
                x: Some(x),
                y: Some(y),
                w: Some(w),
                h: Some(h),
                exact: true,
                ..CardAddInput::new(CardKind::Note)
            };
            // A note under one artboard of a row, with the next row of them below it.
            for blocker in [
                at(1128.0, 40.0, 250.0, 540.0),
                at(584.0, 644.0, 432.0, 540.0),
            ] {
                store.add_card("deck", blocker, None).unwrap();
            }
            let asked = CardAddInput {
                text: Some("@agent say this in three words".into()),
                ..at(607.0, 380.0, 260.0, 170.0)
            };
            let note = store.add_card("deck", asked, None).unwrap();
            store.claim_mentions("deck", "opus").unwrap();
            let reply = store
                .reply_mention("deck", &note.id, "Three words now", "opus")
                .unwrap();
            assert_eq!((reply.x, reply.y), (607.0 - 40.0 - 260.0, 380.0));
            let board = store.get("deck").unwrap();
            assert!(board.edges.iter().any(|e| e.to == reply.id));
        }

        #[test]
        fn store_mentions_claim_and_reply() {
            let root = TempRoot::new();
            let store = root.store();
            let note = store
                .add_card(
                    "deck",
                    CardAddInput::new(CardKind::Note).with_text("@agent shorten the title"),
                    None,
                )
                .unwrap();
            assert_eq!(store.mentions("deck", None, false).unwrap().len(), 1);
            let claimed = store.claim_mentions("deck", "claude").unwrap();
            assert_eq!(claimed[0].picked_by.as_deref(), Some("claude"));
            assert!(store.claim_mentions("deck", "codex").unwrap().is_empty());
            assert_eq!(
                store
                    .get("deck")
                    .unwrap()
                    .card(&note.id)
                    .unwrap()
                    .picked
                    .as_deref(),
                Some("claude")
            );
            assert!(
                store
                    .reply_mention("deck", &note.id, "Done", "codex")
                    .is_err()
            );
            let reply = store
                .reply_mention("deck", &note.id, "Shortened it", "claude")
                .unwrap();
            assert_eq!(reply.text.as_deref(), Some("Shortened it"));
            assert_eq!(reply.updated_by.as_deref(), Some("claude"));
            let board = store.get("deck").unwrap();
            assert!(
                board
                    .edges
                    .iter()
                    .any(|e| e.from == note.id && e.to == reply.id)
            );
            assert_eq!(
                board.card(&note.id).unwrap().answered,
                vec!["agent".to_string()]
            );
            assert!(
                store
                    .mentions("deck", Some("claude"), false)
                    .unwrap()
                    .is_empty()
            );
            assert!(store.mark_answered("deck", &note.id, "claude").is_err());
        }
    }

    mod presence_tests {
        use super::*;

        #[test]
        fn colors_are_stable_and_varied() {
            assert_eq!(agent_color("Claude"), agent_color("claude"));
            assert_eq!(agent_color("codex"), agent_color("codex"));
            assert!(AGENT_PALETTE.contains(&agent_color("anyone").as_str()));
            let names = [
                "claude", "codex", "gemini", "kimi", "glm", "luna", "sol", "terra",
            ];
            let distinct: std::collections::HashSet<String> =
                names.iter().map(|n| agent_color(n)).collect();
            assert!(distinct.len() >= 4, "{distinct:?}");
        }

        #[test]
        fn agent_names_are_sanitized() {
            assert_eq!(
                sanitize_agent_name("  Claude <script>  ").as_deref(),
                Some("Claude script")
            );
            assert_eq!(sanitize_agent_name("Кодекс-2").as_deref(), Some("Кодекс-2"));
            assert_eq!(sanitize_agent_name("<>/"), None);
            assert_eq!(
                sanitize_agent_name(&"x".repeat(40))
                    .unwrap()
                    .chars()
                    .count(),
                presence::MAX_AGENT_NAME
            );
        }

        #[test]
        fn agents_join_move_and_leave() {
            let mut hub = PresenceHub::new();
            let joined = hub.join("Claude", 1_000);
            assert_eq!(joined.color, agent_color("claude"));
            assert_eq!(joined.status, AgentStatus::Idle);
            hub.set_cursor("claude", Some(Point::new(10.0, 20.0)), 2_000);
            hub.set_status("CLAUDE", AgentStatus::Editing, Some("hero".into()), 3_000);
            hub.set_focus("claude", Some("card-1".into()), Some("h1".into()), 3_500);
            let agent = hub.agent("claude").unwrap();
            assert_eq!(agent.name, "Claude");
            assert_eq!(agent.cursor, Some(Point::new(10.0, 20.0)));
            assert_eq!(agent.status, AgentStatus::Editing);
            assert_eq!(agent.element_selector.as_deref(), Some("h1"));
            assert_eq!(agent.last_seen_ms, 3_500);
            hub.join("codex", 1_000);
            assert_eq!(hub.agents().len(), 2);
            let idle = hub.prune_idle(8_000, 5_000);
            assert_eq!(idle, vec!["codex".to_string()]);
            assert!(hub.leave("claude"));
            assert!(!hub.leave("claude"));
            assert!(hub.agents().is_empty());
        }

        #[test]
        fn claims_lock_renew_and_expire() {
            let mut hub = PresenceHub::new();
            let claim = hub
                .claim("art-1", "claude", Some("hero".into()), 1_000, 0)
                .unwrap();
            assert_eq!(claim.expires_at_ms, 1_000);
            let err = hub.claim("art-1", "codex", None, 1_000, 500).unwrap_err();
            assert!(matches!(
                err,
                ModelError::ClaimHeld { ref agent, expires_at_ms: 1_000, .. } if agent == "claude"
            ));
            // The holder renews.
            let renewed = hub.claim("art-1", "Claude", None, 1_000, 900).unwrap();
            assert_eq!(renewed.expires_at_ms, 1_900);
            assert_eq!(hub.claims(900).len(), 1);
            assert_eq!(hub.claim_on("art-1", 1_000).unwrap().agent, "claude");
            assert_eq!(hub.claims_for("claude", 1_000).len(), 1);
            assert!(hub.claims_for("codex", 1_000).is_empty());
            // Expired claims are gone for readers and free for others.
            assert!(hub.claim_on("art-1", 1_900).is_none());
            assert!(hub.claims(2_000).is_empty());
            let taken = hub.claim("art-1", "codex", None, 500, 2_000).unwrap();
            assert_eq!(taken.agent, "codex");
            // Only the holder releases.
            assert!(!hub.release("art-1", "claude"));
            assert!(hub.release("art-1", "codex"));
            assert!(hub.claim_on("art-1", 2_000).is_none());
            hub.claim("a", "claude", None, 100, 0).unwrap();
            hub.claim("b", "claude", None, 10_000, 0).unwrap();
            let expired = hub.prune_expired(5_000);
            assert_eq!(expired.len(), 1);
            assert_eq!(expired[0].target_id, "a");
            // Leaving drops the rest.
            hub.join("claude", 0);
            hub.leave("claude");
            assert!(hub.claims(0).is_empty());
        }

        #[test]
        fn broadcast_ring_buffer_keeps_last_hundred() {
            let mut hub = PresenceHub::new();
            for i in 0..150u64 {
                hub.broadcast("claude", &format!("msg {i}"), None, i);
            }
            let messages: Vec<&AgentMessage> = hub.messages().collect();
            assert_eq!(messages.len(), MESSAGE_CAPACITY);
            assert_eq!(messages[0].text, "msg 50");
            assert_eq!(messages.last().unwrap().text, "msg 149");
            assert_eq!(hub.messages_since(147).len(), 2);
        }

        #[test]
        fn selection_and_event() {
            let mut hub = PresenceHub::new();
            assert!(hub.selection().card_ids.is_empty());
            hub.set_selection(HumanSelection {
                card_ids: vec!["a".into()],
                active_artboard_id: Some("a".into()),
                element: None,
                updated_at_ms: 5,
            });
            assert_eq!(hub.selection().card_ids, vec!["a".to_string()]);
            hub.join("claude", 0);
            hub.claim("a", "claude", None, 10, 0).unwrap();
            match hub.presence_event("deck", 5) {
                BoardEvent::Presence {
                    project,
                    agents,
                    claims,
                } => {
                    assert_eq!(project, "deck");
                    assert_eq!(agents.len(), 1);
                    assert_eq!(claims.len(), 1);
                }
                other => panic!("unexpected {other:?}"),
            }
            assert!(now_ms() > 1_600_000_000_000);
        }
    }

    mod history_tests {
        use super::*;

        #[test]
        fn undo_redo_round_trip() {
            let mut history = History::new(10);
            assert!(!history.can_undo() && !history.can_redo());
            let mut state = 0;
            for next in 1..=3 {
                history.push(state);
                state = next;
            }
            state = history.undo(&state).unwrap();
            assert_eq!(state, 2);
            state = history.undo(&state).unwrap();
            assert_eq!(state, 1);
            assert!(history.can_redo());
            state = history.redo(&state).unwrap();
            assert_eq!(state, 2);
            state = history.redo(&state).unwrap();
            assert_eq!(state, 3);
            assert_eq!(history.redo(&state), None);
            assert_eq!(history.undo_len(), 3);
        }

        #[test]
        fn push_clears_redo() {
            let mut history = History::new(10);
            history.push(1);
            let back = history.undo(&2).unwrap();
            assert_eq!(back, 1);
            assert!(history.can_redo());
            history.push(back);
            assert!(!history.can_redo());
        }

        #[test]
        fn capacity_drops_oldest() {
            let mut history = History::new(2);
            for i in 0..5 {
                history.push(i);
            }
            assert_eq!(history.undo_len(), 2);
            assert_eq!(history.undo(&5), Some(4));
            assert_eq!(history.undo(&4), Some(3));
            assert_eq!(history.undo(&3), None);
            let mut off = History::new(0);
            off.push(1);
            assert!(!off.can_undo());
            assert_eq!(
                History::<u8>::default().capacity(),
                DEFAULT_HISTORY_CAPACITY
            );
            off.clear();
        }

        #[test]
        fn board_snapshots() {
            let mut history = History::new(50);
            let mut board = Board::default();
            history.push(board.clone());
            let card = board
                .add_card(CardAddInput::new(CardKind::Note), None)
                .unwrap();
            history.push(board.clone());
            board
                .update_card(
                    CardUpdate {
                        id: card.id.clone(),
                        title: Some("Edited".into()),
                        ..CardUpdate::default()
                    },
                    None,
                )
                .unwrap();
            board = history.undo(&board).unwrap();
            assert_eq!(board.card(&card.id).unwrap().title, None);
            board = history.undo(&board).unwrap();
            assert!(board.cards.is_empty());
            board = history.redo(&board).unwrap();
            board = history.redo(&board).unwrap();
            assert_eq!(
                board.card(&card.id).unwrap().title.as_deref(),
                Some("Edited")
            );
        }
    }

    mod serde_tests {
        use super::*;

        #[test]
        fn card_add_input_wire_format() {
            let input: CardAddInput = serde_json::from_value(serde_json::json!({
                "kind": "note",
                "text": "hi",
                "in": "Ideas",
                "after": "1A",
                "htmlPath": "a.html",
                "exact": true
            }))
            .unwrap();
            assert_eq!(input.kind, CardKind::Note);
            assert_eq!(input.in_area.as_deref(), Some("Ideas"));
            assert_eq!(input.after.as_deref(), Some("1A"));
            assert_eq!(input.html_path.as_deref(), Some("a.html"));
            assert!(input.exact);
            let back = serde_json::to_value(&input).unwrap();
            assert_eq!(back["in"], "Ideas");
            let bare = serde_json::to_value(CardAddInput::new(CardKind::Idea)).unwrap();
            assert_eq!(bare, serde_json::json!({"kind": "idea"}));
        }

        #[test]
        fn draw_items_untagged() {
            let items: Vec<DrawItem> = serde_json::from_value(serde_json::json!([
                {"shape": "ellipse", "x": 1, "y": 2, "w": 3, "h": 4, "fill": true},
                {"note": "n", "x": 0, "y": 0, "ref": "a"},
                {"arrow": ["a", "1B"]}
            ]))
            .unwrap();
            assert!(matches!(
                items[0],
                DrawItem::Shape {
                    shape: Figure::Ellipse,
                    fill: Some(true),
                    ..
                }
            ));
            assert!(matches!(&items[1], DrawItem::Note { reference: Some(r), .. } if r == "a"));
            assert!(matches!(&items[2], DrawItem::Arrow { arrow } if arrow[1] == "1B"));
        }

        #[test]
        fn board_round_trip() {
            let mut board = Board::default();
            board.sync_artboards(&[ArtboardEntry::new("x.html")]);
            board
                .add_card(
                    CardAddInput::new(CardKind::Note).with_text("@agent"),
                    Some("me"),
                )
                .unwrap();
            let json = serde_json::to_string(&board).unwrap();
            assert!(json.contains("\"htmlPath\":\"x.html\""));
            assert!(json.contains("\"updatedBy\":\"me\""));
            assert!(!json.contains("answered"), "empty vecs are skipped");
            let back: Board = serde_json::from_str(&json).unwrap();
            assert_eq!(back, board);
        }
    }
}
