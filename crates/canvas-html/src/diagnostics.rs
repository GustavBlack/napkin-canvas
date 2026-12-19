//! Layout diagnostics and compact hierarchical tree inspection for [`ArtboardDoc`].
//!
//! Reuses [`hit_test`](crate::hit_test)'s layout box traversal and source mapping so overflow
//! reports and tree summaries stay aligned with hit-testing and patching.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use blitz_dom::{BaseDocument, NodeId};
use canvas_model::Rect;
use serde::{Deserialize, Serialize};

use crate::document::ArtboardDoc;
use crate::hit_test::{LayoutBox, build_hit, collect_boxes};

/// Minimum box dimension (CSS px) considered for overflow diagnostics.
const MIN_BOX_SIZE: f64 = 0.5;

/// Sub-pixel tolerance (CSS px) below which rounding drift is ignored.
const OVERFLOW_EPSILON: f64 = 1.0;

/// Maximum number of overflow issues returned by [`diagnose_overflows`].
const MAX_ISSUES: usize = 50;

/// Maximum number of element lines emitted by [`artboard_tree`].
const MAX_TREE_LINES: usize = 250;

/// Maximum Unicode scalar values in a truncated text snippet.
const MAX_SNIPPET_CHARS: usize = 60;

/// Semantic content tags always reported when clipped by an ancestor's `overflow`.
const CONTENT_TAGS: &[&str] = &[
    "img", "svg", "h1", "h2", "h3", "h4", "h5", "h6", "p", "span", "a", "li", "button", "label",
    "td", "th",
];

const EDGE_NAMES: [&str; 4] = ["left", "top", "right", "bottom"];

/// A single layout overflow or ancestor-clipping issue detected on an artboard.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OverflowIssue {
    pub selector: String,
    pub tag: String,
    pub line: usize,
    /// `"viewport"` (extends past artboard 0..vw x 0..vh) or `"clipped"` (clipped by ancestor `overflow`).
    pub kind: String,
    /// Non-empty list from `["left", "top", "right", "bottom"]`.
    pub edges: Vec<String>,
    pub rect: Rect,
    /// The viewport or ancestor clip rect that was exceeded.
    pub bounds: Rect,
    /// `[left, top, right, bottom]` excess in CSS px (each >= 0).
    pub overflow_px: [f64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_snippet: Option<String>,
}

/// Inspects rendered layout boxes on `artboard` and reports elements that overflow the artboard
/// viewport or are clipped by an ancestor's `overflow` rule.
///
/// Results are sorted descending by maximum overflow distance (CSS px), deduplicated by
/// `(selector, kind)`, and capped at 50 issues.
pub fn diagnose_overflows(artboard: &ArtboardDoc) -> Vec<OverflowIssue> {
    let boxes = collect_boxes(artboard.base_doc());
    diagnose_overflows_with_boxes(artboard, &boxes)
        .into_iter()
        .map(|(_, issue)| issue)
        .collect()
}

/// Produces a compact indented hierarchical overview of rendered elements on `artboard`,
/// starting at `<body>` (depth 0).
///
/// Each line has the form:
/// `<indent><tag>[#<id>][.<c1>.<c2>] [<w>x<h> @<x>,<y>][ L<line>][ "<snippet>"][ [OVERFLOW <edges>]]`
///
/// Unrendered (`display: none`) subtrees and `<html>` are omitted. Output is capped at 250
/// element lines with a trailing `... (<remaining> more elements)` summary if truncated.
pub fn artboard_tree(artboard: &ArtboardDoc, max_depth: Option<usize>) -> String {
    let boxes = collect_boxes(artboard.base_doc());
    let issues = diagnose_overflows_with_boxes(artboard, &boxes);

    // Map each overflowing node to a canonical edge mask [left, top, right, bottom].
    let mut node_overflow_edges: HashMap<NodeId, [bool; 4]> = HashMap::new();
    for (node_id, issue) in &issues {
        let mask = node_overflow_edges.entry(*node_id).or_insert([false; 4]);
        for (i, &edge) in EDGE_NAMES.iter().enumerate() {
            if issue.edges.iter().any(|e| e == edge) {
                mask[i] = true;
            }
        }
    }

    let base_depth = boxes
        .iter()
        .find(|b| b.rendered && b.tag == "body")
        .or_else(|| boxes.iter().find(|b| b.rendered && b.tag != "html"))
        .map(|b| b.depth)
        .unwrap_or(0);

    let mut lines: Vec<String> = Vec::new();
    let mut skipped_after_cap: usize = 0;

    for layout_box in &boxes {
        if !layout_box.rendered || layout_box.tag == "html" {
            continue;
        }
        let rel_depth = layout_box.depth.saturating_sub(base_depth);
        if max_depth.is_some_and(|limit| rel_depth > limit) {
            continue;
        }
        if lines.len() >= MAX_TREE_LINES {
            skipped_after_cap += 1;
            continue;
        }

        let hit = build_hit(artboard, layout_box);
        let mut line = String::new();
        for _ in 0..rel_depth {
            line.push_str("  ");
        }
        line.push_str(&hit.tag);
        if let Some(id) = &hit.id_attr {
            line.push('#');
            line.push_str(id);
        }
        for class in &hit.classes {
            line.push('.');
            line.push_str(class);
        }

        let w = layout_box.rect.w.round() as i64;
        let h = layout_box.rect.h.round() as i64;
        let x = layout_box.rect.x.round() as i64;
        let y = layout_box.rect.y.round() as i64;
        let _ = write!(line, " [{w}x{h} @{x},{y}]");

        if hit.line > 0 {
            let _ = write!(line, " L{}", hit.line);
        }

        if let Some(snippet) = make_text_snippet(hit.text.as_deref()) {
            let escaped = snippet.replace('"', "\\\"");
            let _ = write!(line, " \"{escaped}\"");
        }

        if let Some(mask) = node_overflow_edges.get(&layout_box.node_id) {
            let edges: Vec<&str> = EDGE_NAMES
                .iter()
                .enumerate()
                .filter_map(|(i, &name)| mask[i].then_some(name))
                .collect();
            if !edges.is_empty() {
                let _ = write!(line, " [OVERFLOW {}]", edges.join(","));
            }
        }

        lines.push(line);
    }

    let mut out = lines.join("\n");
    if skipped_after_cap > 0 {
        let _ = write!(out, "\n... ({skipped_after_cap} more elements)");
    }
    out
}

fn diagnose_overflows_with_boxes(
    artboard: &ArtboardDoc,
    boxes: &[LayoutBox],
) -> Vec<(NodeId, OverflowIssue)> {
    let doc = artboard.base_doc();
    let viewport_rect = Rect::new(
        0.0,
        0.0,
        artboard.viewport[0] as f64,
        artboard.viewport[1] as f64,
    );
    let mut issues: Vec<(NodeId, OverflowIssue)> = Vec::new();

    for layout_box in boxes {
        if !layout_box.rendered || layout_box.is_root_like() {
            continue;
        }
        if layout_box.rect.w <= MIN_BOX_SIZE || layout_box.rect.h <= MIN_BOX_SIZE {
            continue;
        }

        let clip_is_viewport = layout_box
            .clip
            .is_some_and(|c| rects_approx_eq(&c, &viewport_rect));

        let clipped_overflow = match layout_box.clip {
            Some(clip) if !clip_is_viewport => {
                overflow_exceeding(&layout_box.rect, &clip).map(|ov| (clip, ov))
            }
            _ => None,
        };

        let viewport_overflow = match layout_box.clip {
            None => overflow_exceeding(&layout_box.rect, &viewport_rect),
            Some(_) if clip_is_viewport => overflow_exceeding(&layout_box.rect, &viewport_rect),
            Some(clip) => {
                viewport_overflow_unstopped_by_clip(&layout_box.rect, &clip, &viewport_rect)
            }
        };

        if clipped_overflow.is_none() && viewport_overflow.is_none() {
            continue;
        }

        let hit = build_hit(artboard, layout_box);
        let has_text = hit.text.as_deref().is_some_and(|t| !t.trim().is_empty());
        let is_content_tag = CONTENT_TAGS.contains(&layout_box.tag.as_str());
        let text_snippet = make_text_snippet(hit.text.as_deref());

        if let Some((clip_bounds, (edges, overflow_px))) = clipped_overflow
            && (has_text || is_content_tag)
            && !(layout_box.tag == "img" && is_object_fit_cover(doc, layout_box.node_id))
        {
            issues.push((
                layout_box.node_id,
                OverflowIssue {
                    selector: hit.selector.clone(),
                    tag: hit.tag.clone(),
                    line: hit.line,
                    kind: "clipped".to_string(),
                    edges,
                    rect: layout_box.rect,
                    bounds: clip_bounds,
                    overflow_px,
                    text_snippet: text_snippet.clone(),
                },
            ));
        }

        if let Some((edges, overflow_px)) = viewport_overflow
            && is_meaningful_viewport_element(doc, layout_box.node_id, has_text, is_content_tag)
        {
            issues.push((
                layout_box.node_id,
                OverflowIssue {
                    selector: hit.selector,
                    tag: hit.tag,
                    line: hit.line,
                    kind: "viewport".to_string(),
                    edges,
                    rect: layout_box.rect,
                    bounds: viewport_rect,
                    overflow_px,
                    text_snippet,
                },
            ));
        }
    }

    issues.sort_by(|(_, a), (_, b)| {
        max_overflow_px(b)
            .total_cmp(&max_overflow_px(a))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.selector.cmp(&b.selector))
            .then_with(|| a.kind.cmp(&b.kind))
    });

    let mut seen: HashSet<(String, String)> = HashSet::new();
    issues.retain(|(_, issue)| seen.insert((issue.selector.clone(), issue.kind.clone())));
    issues.truncate(MAX_ISSUES);
    issues
}

fn overflow_exceeding(rect: &Rect, bounds: &Rect) -> Option<(Vec<String>, [f64; 4])> {
    let raw = [
        (bounds.x - rect.x).max(0.0),
        (bounds.y - rect.y).max(0.0),
        ((rect.x + rect.w) - (bounds.x + bounds.w)).max(0.0),
        ((rect.y + rect.h) - (bounds.y + bounds.h)).max(0.0),
    ];
    let mut edges = Vec::new();
    let mut amounts = [0.0; 4];
    for i in 0..4 {
        if raw[i] > OVERFLOW_EPSILON {
            edges.push(EDGE_NAMES[i].to_string());
            amounts[i] = raw[i];
        }
    }
    if edges.is_empty() {
        None
    } else {
        Some((edges, amounts))
    }
}

/// Checks whether `rect` extends beyond `viewport` along edges that are not already clipped
/// strictly inside `viewport` by an interior `overflow` ancestor.
fn viewport_overflow_unstopped_by_clip(
    rect: &Rect,
    clip: &Rect,
    viewport: &Rect,
) -> Option<(Vec<String>, [f64; 4])> {
    let raw = [
        (viewport.x - rect.x).max(0.0),
        (viewport.y - rect.y).max(0.0),
        ((rect.x + rect.w) - (viewport.x + viewport.w)).max(0.0),
        ((rect.y + rect.h) - (viewport.y + viewport.h)).max(0.0),
    ];
    let clip_reaches_edge = [
        clip.x <= viewport.x + OVERFLOW_EPSILON,
        clip.y <= viewport.y + OVERFLOW_EPSILON,
        clip.x + clip.w >= viewport.x + viewport.w - OVERFLOW_EPSILON,
        clip.y + clip.h >= viewport.y + viewport.h - OVERFLOW_EPSILON,
    ];
    let mut edges = Vec::new();
    let mut amounts = [0.0; 4];
    for i in 0..4 {
        if raw[i] > OVERFLOW_EPSILON && clip_reaches_edge[i] {
            edges.push(EDGE_NAMES[i].to_string());
            amounts[i] = raw[i];
        }
    }
    if edges.is_empty() {
        None
    } else {
        Some((edges, amounts))
    }
}

fn rects_approx_eq(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= OVERFLOW_EPSILON
        && (a.y - b.y).abs() <= OVERFLOW_EPSILON
        && ((a.x + a.w) - (b.x + b.w)).abs() <= OVERFLOW_EPSILON
        && ((a.y + a.h) - (b.y + b.h)).abs() <= OVERFLOW_EPSILON
}

fn max_overflow_px(issue: &OverflowIssue) -> f64 {
    issue.overflow_px.iter().copied().fold(0.0_f64, f64::max)
}

fn is_object_fit_cover(doc: &BaseDocument, node_id: NodeId) -> bool {
    if doc
        .resolved_style_value(node_id, "object-fit")
        .eq_ignore_ascii_case("cover")
    {
        return true;
    }
    if let Some(parent_id) = doc.get_node(node_id).and_then(|n| n.parent)
        && doc
            .resolved_style_value(parent_id, "object-fit")
            .eq_ignore_ascii_case("cover")
    {
        return true;
    }
    false
}

fn is_meaningful_viewport_element(
    doc: &BaseDocument,
    node_id: NodeId,
    has_text: bool,
    is_content_tag: bool,
) -> bool {
    if has_text || is_content_tag {
        return true;
    }
    if has_visual_decoration(doc, node_id) {
        return true;
    }
    !has_element_children(doc, node_id)
}

fn has_visual_decoration(doc: &BaseDocument, node_id: NodeId) -> bool {
    let bg = doc.resolved_style_value(node_id, "background-color");
    if !bg.is_empty() && bg != "rgba(0, 0, 0, 0)" && bg != "transparent" {
        return true;
    }
    let bg_img = doc.resolved_style_value(node_id, "background-image");
    if !bg_img.is_empty() && bg_img != "none" {
        return true;
    }
    for prop in [
        "border-top-style",
        "border-right-style",
        "border-bottom-style",
        "border-left-style",
    ] {
        let style = doc.resolved_style_value(node_id, prop);
        if !style.is_empty() && style != "none" && style != "hidden" {
            return true;
        }
    }
    false
}

fn has_element_children(doc: &BaseDocument, node_id: NodeId) -> bool {
    doc.get_node(node_id).is_some_and(|node| {
        node.children
            .iter()
            .any(|&child_id| doc.get_node(child_id).is_some_and(|c| c.is_element()))
    })
}

/// Collapses whitespace and truncates safely at `MAX_SNIPPET_CHARS` Unicode scalar values.
fn make_text_snippet(text: Option<&str>) -> Option<String> {
    let collapsed = text?.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(MAX_SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        let prefix: String = head.chars().take(MAX_SNIPPET_CHARS - 1).collect();
        Some(format!("{prefix}…"))
    } else {
        Some(head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DEFAULT_VIEWPORT;
    use std::path::Path;

    fn deck_slide(name: &str) -> ArtboardDoc {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/demo-deck")
            .join(name);
        ArtboardDoc::from_file(&path, DEFAULT_VIEWPORT, 1.0).unwrap()
    }

    #[test]
    fn clean_demo_deck_slides_have_no_overflows() {
        for name in ["01-cover.html", "02-overview.html"] {
            let artboard = deck_slide(name);
            let issues = diagnose_overflows(&artboard);
            assert!(
                issues.is_empty(),
                "{name} should have no overflow issues, found: {issues:#?}"
            );
        }
    }

    #[test]
    fn detects_viewport_overflow_right_and_bottom() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; width: 800px; height: 600px; }
            .spill {
                position: absolute;
                left: 700px;
                top: 520px;
                width: 250px;
                height: 150px;
                background: #2563eb;
                color: #fff;
            }
        </style></head><body>
            <div class="spill">Overflowing card</div>
        </body></html>"#;
        let artboard = ArtboardDoc::from_html(html.to_string(), None, [800, 600], 1.0).unwrap();
        let issues = diagnose_overflows(&artboard);
        assert_eq!(issues.len(), 1, "{issues:#?}");
        let issue = &issues[0];
        assert_eq!(issue.kind, "viewport");
        assert_eq!(issue.tag, "div");
        assert_eq!(issue.edges, vec!["right", "bottom"]);
        assert_eq!(issue.bounds, Rect::new(0.0, 0.0, 800.0, 600.0));
        assert!(
            (issue.overflow_px[2] - 150.0).abs() < 0.5,
            "{:?}",
            issue.overflow_px
        );
        assert!(
            (issue.overflow_px[3] - 70.0).abs() < 0.5,
            "{:?}",
            issue.overflow_px
        );
        assert_eq!(issue.text_snippet.as_deref(), Some("Overflowing card"));

        let tree = artboard_tree(&artboard, None);
        assert!(
            tree.contains("[OVERFLOW right,bottom]"),
            "tree should annotate overflow:\n{tree}"
        );
    }

    #[test]
    fn detects_clipped_element_inside_overflow_hidden_and_ignores_decorative() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            .box { width: 160px; height: 80px; overflow: hidden; position: relative; }
            .decor { position: absolute; left: 0; top: 0; width: 320px; height: 140px; }
            .copy { width: 300px; height: 120px; margin: 0; }
        </style></head><body>
            <div class="box">
                <div class="decor"></div>
                <p class="copy">Clipped paragraph text</p>
            </div>
        </body></html>"#;
        let artboard = ArtboardDoc::from_html(html.to_string(), None, [800, 600], 1.0).unwrap();
        let issues = diagnose_overflows(&artboard);
        assert_eq!(issues.len(), 1, "{issues:#?}");
        let issue = &issues[0];
        assert_eq!(issue.kind, "clipped");
        assert_eq!(issue.tag, "p");
        assert_eq!(issue.edges, vec!["right", "bottom"]);
        assert_eq!(issue.bounds, Rect::new(0.0, 0.0, 160.0, 80.0));
        assert!((issue.overflow_px[2] - 140.0).abs() < 0.5);
        assert!((issue.overflow_px[3] - 40.0).abs() < 0.5);
        assert_eq!(
            issue.text_snippet.as_deref(),
            Some("Clipped paragraph text")
        );
    }

    #[test]
    fn skips_clipped_img_with_object_fit_cover_and_reports_viewport_under_body_overflow_hidden() {
        let html = r#"<!doctype html><html><head><style>
            html, body { margin: 0; width: 400px; height: 300px; overflow: hidden; }
            .frame { width: 100px; height: 100px; overflow: hidden; }
            .cover-img { width: 200px; height: 200px; object-fit: cover; display: block; }
            .offscreen { position: absolute; left: 350px; top: 10px; width: 120px; height: 40px; }
        </style></head><body>
            <div class="frame">
                <img class="cover-img" src="data:image/svg+xml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHdpZHRoPScyMDAnIGhlaWdodD0nMjAwJy8+">
            </div>
            <p class="offscreen">Past right edge</p>
        </body></html>"#;
        let artboard = ArtboardDoc::from_html(html.to_string(), None, [400, 300], 1.0).unwrap();
        let issues = diagnose_overflows(&artboard);
        assert_eq!(issues.len(), 1, "{issues:#?}");
        assert_eq!(issues[0].kind, "viewport");
        assert_eq!(issues[0].tag, "p");
        assert_eq!(issues[0].edges, vec!["right"]);
    }

    #[test]
    fn artboard_tree_formats_cyrillic_and_respects_max_depth() {
        let artboard = deck_slide("01-cover.html");
        let full = artboard_tree(&artboard, None);
        let first_line = full.lines().next().expect("non-empty tree");
        assert!(first_line.starts_with("body ["), "root line: {first_line}");
        assert!(
            full.contains("h1.hero-title ["),
            "tree should include h1.hero-title:\n{full}"
        );
        assert!(
            full.contains("The canvas for people who design by directing agents"),
            "tree should preserve Cyrillic text:\n{full}"
        );
        // Long Cyrillic paragraph (> 60 Unicode scalar values) must truncate cleanly on char boundary.
        assert!(
            full.contains("p.hero-sub ["),
            "tree should include p.hero-sub:\n{full}"
        );
        let sub_line = full
            .lines()
            .find(|l| l.contains("p.hero-sub"))
            .expect("hero-sub line");
        assert!(
            sub_line.contains('…'),
            "long Cyrillic snippet should end with ellipsis: {sub_line}"
        );

        let shallow = artboard_tree(&artboard, Some(1));
        let shallow_lines: Vec<_> = shallow.lines().collect();
        assert_eq!(
            shallow_lines.len(),
            2,
            "depth <= 1 is body + .slide:\n{shallow}"
        );
        assert!(shallow_lines[0].starts_with("body "));
        assert!(shallow_lines[1].starts_with("  div.slide.slide-cover "));
    }

    #[test]
    fn text_snippet_truncates_utf8_cyrillic_safely() {
        let long_cyrillic = "Съешь же ещё этих мягких французских булок да выпей чаю — и повтори это предложение ещё один раз";
        let snippet = make_text_snippet(Some(long_cyrillic)).unwrap();
        assert_eq!(snippet.chars().count(), MAX_SNIPPET_CHARS);
        assert!(snippet.ends_with('…'));
    }

    #[test]
    fn artboard_tree_caps_at_250_lines_and_skips_display_none() {
        let mut items = String::new();
        items.push_str("<div style=\"display:none\"><p>hidden</p></div>");
        for i in 0..260 {
            let _ = write!(items, "<span class=\"item\">#{i}</span>");
        }
        let html = format!("<!doctype html><html><body>{items}</body></html>");
        let artboard = ArtboardDoc::from_html(html, None, [800, 600], 1.0).unwrap();
        let tree = artboard_tree(&artboard, None);
        assert!(!tree.contains("hidden"), "display:none should be omitted");
        let lines: Vec<_> = tree.lines().collect();
        // 250 element lines + 1 summary line
        assert_eq!(lines.len(), MAX_TREE_LINES + 1);
        // 1 body + 260 spans = 261 rendered elements -> 11 remaining
        assert_eq!(lines.last(), Some(&"... (11 more elements)"));
    }
}
