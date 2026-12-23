//! Layout inspection and hit-testing over a resolved [`ArtboardDoc`], mapped back to exact
//! source byte spans through the [`SourceMap`](crate::source_map::SourceMap).
//!
//! Coordinates are artboard CSS pixels with the origin at the top-left of the document.
//! Element boxes come from `BaseDocument::get_client_bounding_rect`, which accumulates each
//! node's `final_layout().location` up the *containing-block* chain (`Node::containing_block`:
//! the out-of-flow containing block for positioned boxes, otherwise the layout parent) and
//! unions per-line fragments for non-atomic inline elements such as `<span>`.
//! CSS transforms are not applied to these boxes.

use std::collections::BTreeMap;

use blitz_dom::{BaseDocument, Node, NodeId, local_name};
use canvas_model::{ByteSpan, ElementHit, Rect};

use crate::document::ArtboardDoc;
use crate::source_map::SourceElement;

/// Elements whose whole subtree is metadata / never painted.
const SKIPPED_SUBTREES: &[&str] = &[
    "head", "style", "script", "meta", "link", "title", "template", "noscript", "base",
];

/// Computed properties reported in [`ElementHit::styles`].
const STYLE_SUMMARY: &[&str] = &[
    "display",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "line-height",
    "letter-spacing",
    "text-align",
    "color",
    "background-color",
    "padding",
    "border-radius",
    "opacity",
];

/// Layout-only record for one element, gathered in DOM preorder.
#[derive(Debug, Clone)]
pub(crate) struct LayoutBox {
    pub(crate) node_id: NodeId,
    /// Preorder index among emitted boxes (later = painted later in normal flow).
    pub(crate) order: usize,
    /// DOM depth (root `<html>` = 0).
    pub(crate) depth: usize,
    pub(crate) tag: String,
    pub(crate) rect: Rect,
    /// Intersection of overflow-clipping ancestors' boxes, if any.
    pub(crate) clip: Option<Rect>,
    /// Whether the element (and every ancestor) generates boxes (`display != none`).
    pub(crate) rendered: bool,
    /// `rendered`, `visibility: visible` and non-empty box.
    pub(crate) hittable: bool,
    /// 0-based index among all elements with the same tag in document order.
    pub(crate) tag_occurrence: usize,
}

impl LayoutBox {
    fn contains(&self, x: f64, y: f64) -> bool {
        self.hittable
            && contains_half_open(&self.rect, x, y)
            && self.clip.is_none_or(|clip| contains_half_open(&clip, x, y))
    }

    pub(crate) fn is_root_like(&self) -> bool {
        self.tag == "html" || self.tag == "body"
    }
}

/// Every element in the artboard's `<body>` (plus `<html>`/`<body>` themselves), in preorder,
/// with its artboard-space box, computed style summary and source mapping.
pub fn inspect_elements(artboard: &ArtboardDoc) -> Vec<ElementHit> {
    collect_boxes(artboard.base_doc())
        .iter()
        .map(|layout_box| build_hit(artboard, layout_box))
        .collect()
}

/// Every visible `<a href>` link whose URI uses an allowed external scheme (`http://`,
/// `https://`, `mailto:`, `tel:`), returned as `(css_rect, href)` clipped to any
/// overflow-clipping ancestor. Used to emit clickable PDF `/Link` annotations.
pub fn extract_links(artboard: &ArtboardDoc) -> Vec<(Rect, String)> {
    let base = artboard.base_doc();
    let mut links = Vec::new();
    for layout_box in collect_boxes(base) {
        if !layout_box.hittable || layout_box.tag != "a" {
            continue;
        }
        let Some(node) = base.get_node(layout_box.node_id) else {
            continue;
        };
        let Some(href) = node.attr(local_name!("href")).map(str::trim) else {
            continue;
        };
        let lower = href.to_ascii_lowercase();
        let allowed = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || lower.starts_with("tel:");
        if !allowed || href.contains('\0') {
            continue;
        }
        let rect = match layout_box.clip {
            Some(clip) => {
                let x0 = layout_box.rect.x.max(clip.x);
                let y0 = layout_box.rect.y.max(clip.y);
                let x1 = (layout_box.rect.x + layout_box.rect.w).min(clip.x + clip.w);
                let y1 = (layout_box.rect.y + layout_box.rect.h).min(clip.y + clip.h);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                Rect::new(x0, y0, x1 - x0, y1 - y0)
            }
            None => layout_box.rect,
        };
        if rect.w > 0.0 && rect.h > 0.0 {
            links.push((rect, href.to_owned()));
        }
    }
    links
}

/// The element under `(x, y)` best suited for selection: the deepest visible element, ties
/// broken by the smaller box, then paint order. `<html>`/`<body>` are only returned when
/// nothing else is under the point.
pub fn hit_test(artboard: &ArtboardDoc, x: f64, y: f64) -> Option<ElementHit> {
    let boxes = collect_boxes(artboard.base_doc());
    let stack = stack_at(&boxes, x, y);
    let best = stack
        .iter()
        .find(|b| !b.is_root_like())
        .or_else(|| stack.first())?;
    Some(build_hit(artboard, best))
}

/// Every visible element under `(x, y)`, deepest first (for Alt+click / layer picking).
pub fn hit_test_stack(artboard: &ArtboardDoc, x: f64, y: f64) -> Vec<ElementHit> {
    let boxes = collect_boxes(artboard.base_doc());
    stack_at(&boxes, x, y)
        .into_iter()
        .map(|layout_box| build_hit(artboard, layout_box))
        .collect()
}

/// Resolves the DOM [`NodeId`] of `selector` using the same source-map-first, CSS-selector-fallback
/// strategy as [`find_element_by_selector`], without building the full [`ElementHit`].
pub(crate) fn find_element_node_id(artboard: &ArtboardDoc, selector: &str) -> Option<NodeId> {
    let selector = selector.trim();
    if selector.is_empty() {
        return None;
    }
    let doc = artboard.base_doc();
    if !artboard.source_map_dirty
        && let Some(target) = artboard.source_map.find_by_selector(selector)
    {
        let boxes = collect_boxes(doc);
        if let Some(layout_box) = boxes.iter().find(|layout_box| {
            match_source(artboard, layout_box).is_some_and(|el| same_source(el, target))
        }) {
            return Some(layout_box.node_id);
        }
    }
    doc.query_selector(selector).ok().flatten()
}

/// Finds an element by selector: first through the source map (so the result carries the exact
/// byte spans of that source element), then through Blitz's CSS selector engine on the DOM.
pub fn find_element_by_selector(artboard: &ArtboardDoc, selector: &str) -> Option<ElementHit> {
    let selector = selector.trim();
    if selector.is_empty() {
        return None;
    }
    let doc = artboard.base_doc();
    let boxes = collect_boxes(doc);

    if let Some(target) = artboard.source_map.find_by_selector(selector) {
        let found = boxes.iter().find(|layout_box| {
            match_source(artboard, layout_box).is_some_and(|el| same_source(el, target))
        });
        if let Some(layout_box) = found {
            return Some(build_hit(artboard, layout_box));
        }
    }

    let node_id = doc.query_selector(selector).ok().flatten()?;
    let layout_box = boxes.iter().find(|b| b.node_id == node_id)?;
    Some(build_hit(artboard, layout_box))
}

/// Looks up an element by the `node_id` reported in a previous [`ElementHit`]. Text node ids
/// resolve to their parent element. Ids are only stable until the document is rebuilt.
pub fn find_element_by_node_id(artboard: &ArtboardDoc, node_id: usize) -> Option<ElementHit> {
    let doc = artboard.base_doc();
    let mut id = NodeId::from_u64(node_id as u64);
    let node = doc.get_node(id)?;
    if !node.is_element() {
        id = node.parent?;
    }
    let boxes = collect_boxes(doc);
    let layout_box = boxes.iter().find(|b| b.node_id == id)?;
    Some(build_hit(artboard, layout_box))
}

fn stack_at(boxes: &[LayoutBox], x: f64, y: f64) -> Vec<&LayoutBox> {
    let mut stack: Vec<&LayoutBox> = boxes.iter().filter(|b| b.contains(x, y)).collect();
    stack.sort_by(|a, b| {
        b.depth
            .cmp(&a.depth)
            .then_with(|| area(&a.rect).total_cmp(&area(&b.rect)))
            .then_with(|| b.order.cmp(&a.order))
    });
    stack
}

pub(crate) fn collect_boxes(doc: &BaseDocument) -> Vec<LayoutBox> {
    struct Frame {
        node_id: NodeId,
        depth: usize,
        parent_rendered: bool,
        clip: Option<Rect>,
        /// False inside skipped subtrees and SVG internals (counted for tag occurrence only).
        emit: bool,
    }

    let mut boxes = Vec::new();
    let Some(root) = doc.try_root_element() else {
        return boxes;
    };
    let mut occurrences: BTreeMap<String, usize> = BTreeMap::new();
    let mut stack = vec![Frame {
        node_id: root.id,
        depth: 0,
        parent_rendered: true,
        clip: None,
        emit: true,
    }];

    while let Some(frame) = stack.pop() {
        let Some(node) = doc.get_node(frame.node_id) else {
            continue;
        };
        let Some(element) = node.element_data() else {
            continue;
        };
        let tag = lowercase_tag(element);
        let occurrence = occurrences.entry(tag.clone()).or_insert(0);
        let tag_occurrence = *occurrence;
        *occurrence += 1;

        let emit = frame.emit && !SKIPPED_SUBTREES.contains(&tag.as_str());
        let mut child_emit = emit;
        let mut child_rendered = false;
        let mut child_clip = frame.clip;

        if emit {
            let display = doc.resolved_style_value(node.id, "display");
            let rendered = frame.parent_rendered && !display.is_empty() && display != "none";
            let rect = if rendered {
                doc.get_client_bounding_rect(node.id)
                    .map(|r| Rect::new(r.x, r.y, r.width, r.height))
                    .unwrap_or_default()
            } else {
                Rect::default()
            };
            let visible = rendered
                && !matches!(
                    doc.resolved_style_value(node.id, "visibility").as_str(),
                    "hidden" | "collapse"
                );
            let hittable = visible && rect.w > 0.0 && rect.h > 0.0;

            if rendered && clips_overflow(doc, node) {
                child_clip = Some(match frame.clip {
                    Some(clip) => intersect(&clip, &rect),
                    None => rect,
                });
            }
            child_rendered = rendered;
            // The <svg> root is one replaced box; its children have no layout of their own.
            if element.name.ns == blitz_dom::ns!(svg) {
                child_emit = false;
            }

            boxes.push(LayoutBox {
                node_id: node.id,
                order: boxes.len(),
                depth: frame.depth,
                tag,
                rect,
                clip: frame.clip,
                rendered,
                hittable,
                tag_occurrence,
            });
        }

        for &child in node.children.iter().rev() {
            stack.push(Frame {
                node_id: child,
                depth: frame.depth + 1,
                parent_rendered: child_rendered,
                clip: child_clip,
                emit: child_emit,
            });
        }
    }
    boxes
}

fn lowercase_tag(element: &blitz_dom::ElementData) -> String {
    let local: &str = &element.name.local;
    local.to_ascii_lowercase()
}

fn clips_overflow(doc: &BaseDocument, node: &Node) -> bool {
    ["overflow-x", "overflow-y"].iter().any(|prop| {
        let value = doc.resolved_style_value(node.id, prop);
        !value.is_empty() && value != "visible"
    })
}

pub(crate) fn build_hit(artboard: &ArtboardDoc, layout_box: &LayoutBox) -> ElementHit {
    let doc = artboard.base_doc();
    let node = doc
        .get_node(layout_box.node_id)
        .expect("layout box refers to a live node");
    let (id_attr, classes) = id_and_classes(node);
    let text = direct_text(doc, node);
    let source = match_source(artboard, layout_box);

    let mut styles = BTreeMap::new();
    for &prop in STYLE_SUMMARY {
        let value = doc.resolved_style_value(layout_box.node_id, prop);
        if !value.is_empty() {
            styles.insert(prop.to_string(), value);
        }
    }
    if !layout_box.rendered {
        styles.insert("display".to_string(), "none".to_string());
    }

    let (selector, byte_span, text_span, style_attr_span, open_tag_insert_pos, line, editable) =
        match source {
            Some(el) => (
                el.selector.clone(),
                el.byte_span,
                el.text_span,
                el.style_attr_span,
                el.open_tag_insert_pos,
                el.line,
                el.editable_text,
            ),
            None => (
                dom_selector(doc, layout_box.node_id),
                ByteSpan::default(),
                None,
                None,
                0,
                0,
                false,
            ),
        };

    ElementHit {
        node_id: layout_box.node_id.as_u64() as usize,
        tag: layout_box.tag.clone(),
        id_attr,
        classes,
        selector,
        rect: layout_box.rect,
        text,
        byte_span,
        text_span,
        style_attr_span,
        open_tag_insert_pos,
        line,
        styles,
        editable_text: editable,
    }
}

/// Maps a DOM element to its source element.
///
/// `nth_tag_occurrence` is passed as the **0-based** index of the element among all elements
/// with the same (lowercased) tag in document order, counting `<head>` and SVG internals too.
/// Because a wrong match would make a later patch write into the wrong element, every candidate
/// is checked against the DOM (tag, `id`, class set, direct text); if the positional lookup
/// fails that check, a lookup by attributes/text alone is tried, and otherwise the element is
/// reported as unmapped (not editable).
fn match_source<'a>(
    artboard: &'a ArtboardDoc,
    layout_box: &LayoutBox,
) -> Option<&'a SourceElement> {
    let doc = artboard.base_doc();
    let node = doc.get_node(layout_box.node_id)?;
    let (id_attr, classes) = id_and_classes(node);
    let text = direct_text(doc, node);
    let lookup = |nth: Option<usize>| {
        artboard
            .source_map
            .find_best_match(
                &layout_box.tag,
                id_attr.as_deref(),
                &classes,
                text.as_deref(),
                nth,
            )
            .filter(|el| {
                plausible_match(
                    el,
                    &layout_box.tag,
                    id_attr.as_deref(),
                    &classes,
                    text.as_deref(),
                )
            })
    };
    lookup(Some(layout_box.tag_occurrence)).or_else(|| lookup(None))
}

/// Whether `el` can be the source of a DOM element with these properties. Rejects, among
/// others, an implicit `<body>` mapping onto some other tag and off-by-one positional matches.
fn plausible_match(
    el: &SourceElement,
    tag: &str,
    id: Option<&str>,
    classes: &[String],
    text: Option<&str>,
) -> bool {
    if !el.tag.eq_ignore_ascii_case(tag) {
        return false;
    }
    let source_id = el
        .id_attr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if source_id != id {
        return false;
    }
    let mut source_classes: Vec<&str> = el.classes.iter().map(String::as_str).collect();
    let mut dom_classes: Vec<&str> = classes.iter().map(String::as_str).collect();
    source_classes.sort_unstable();
    source_classes.dedup();
    dom_classes.sort_unstable();
    dom_classes.dedup();
    if source_classes != dom_classes {
        return false;
    }
    match (el.text_preview.as_deref().map(collapse_whitespace), text) {
        (Some(preview), Some(text)) if !preview.is_empty() => text.contains(&preview),
        (Some(preview), None) => preview.is_empty(),
        _ => true,
    }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn same_source(a: &SourceElement, b: &SourceElement) -> bool {
    a.index == b.index && a.byte_span == b.byte_span
}

fn id_and_classes(node: &Node) -> (Option<String>, Vec<String>) {
    let id = node
        .attr(local_name!("id"))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let classes = node
        .attr(local_name!("class"))
        .map(|c| c.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    (id, classes)
}

/// Text of the element's direct text-node children, whitespace-collapsed (runs separated by
/// child elements are joined with a space).
fn direct_text(doc: &BaseDocument, node: &Node) -> Option<String> {
    let mut raw = String::new();
    for &child in node.children.iter() {
        match doc.get_node(child) {
            Some(child) if child.is_text_node() => {
                if let Some(text) = child.text_data() {
                    raw.push_str(&text.content);
                }
            }
            Some(child) if child.is_element() => raw.push(' '),
            _ => {}
        }
    }
    let collapsed = collapse_whitespace(&raw);
    (!collapsed.is_empty()).then_some(collapsed)
}

/// CSS selector derived from the DOM path, for elements the source map can't place
/// (e.g. an implicit `<body>`). Stops at the nearest ancestor with an `id`.
fn dom_selector(doc: &BaseDocument, node_id: NodeId) -> String {
    let mut parts = Vec::new();
    let mut current = doc.get_node(node_id);
    while let Some(node) = current {
        let Some(element) = node.element_data() else {
            break;
        };
        let tag = lowercase_tag(element);
        let (id, classes) = id_and_classes(node);
        if let Some(id) = id {
            parts.push(format!("#{}", css_escape(&id)));
            break;
        }
        let mut part = tag.clone();
        for class in &classes {
            part.push('.');
            part.push_str(&css_escape(class));
        }
        if let Some(parent) = node.parent.and_then(|p| doc.get_node(p)) {
            let same_tag: Vec<NodeId> = parent
                .children
                .iter()
                .copied()
                .filter(|&c| {
                    doc.get_node(c)
                        .and_then(Node::element_data)
                        .is_some_and(|e| lowercase_tag(e) == tag)
                })
                .collect();
            if same_tag.len() > 1
                && let Some(pos) = same_tag.iter().position(|&c| c == node.id)
            {
                part.push_str(&format!(":nth-of-type({})", pos + 1));
            }
        }
        parts.push(part);
        if tag == "html" || tag == "body" {
            break;
        }
        current = node.parent.and_then(|p| doc.get_node(p));
    }
    parts.reverse();
    parts.join(" > ")
}

fn css_escape(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    for (i, ch) in ident.chars().enumerate() {
        let needs_escape = !(ch.is_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii())
            || (i == 0 && ch.is_ascii_digit());
        if needs_escape {
            if ch.is_ascii_digit() {
                out.push_str(&format!("\\{:x} ", ch as u32));
            } else {
                out.push('\\');
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn contains_half_open(rect: &Rect, x: f64, y: f64) -> bool {
    x >= rect.x && x < rect.x + rect.w && y >= rect.y && y < rect.y + rect.h
}

fn intersect(a: &Rect, b: &Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = (a.x + a.w).min(b.x + b.w);
    let bottom = (a.y + a.h).min(b.y + b.h);
    Rect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
}

fn area(rect: &Rect) -> f64 {
    rect.w.max(0.0) * rect.h.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DEFAULT_VIEWPORT;
    use std::path::Path;

    fn cover() -> ArtboardDoc {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck/01-cover.html");
        ArtboardDoc::from_file(&path, DEFAULT_VIEWPORT, 1.0).unwrap()
    }

    fn by_class<'a>(hits: &'a [ElementHit], class: &str) -> &'a ElementHit {
        hits.iter()
            .find(|h| h.classes.iter().any(|c| c == class))
            .unwrap_or_else(|| panic!("no element with class {class}"))
    }

    #[test]
    fn inspect_reports_layout_styles_and_source_spans() {
        let artboard = cover();
        let hits = inspect_elements(&artboard);

        // Preorder starting at <html>, metadata skipped.
        assert_eq!(hits[0].tag, "html");
        assert!(
            hits.iter()
                .all(|h| !["head", "title", "link", "style", "meta"].contains(&h.tag.as_str()))
        );
        // SVG internals are not reported, the <svg> root is.
        assert!(hits.iter().any(|h| h.tag == "svg"));
        assert!(hits.iter().all(|h| h.tag != "rect" && h.tag != "stop"));

        let slide = by_class(&hits, "slide");
        assert_eq!(slide.rect, Rect::new(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(
            slide.styles.get("display").map(String::as_str),
            Some("flex")
        );
        assert!(slide.line > 0);
        assert!(
            artboard.html[slide.byte_span.start..].starts_with("<div class=\"slide slide-cover\">")
        );

        let title = by_class(&hits, "hero-title");
        assert_eq!(title.tag, "h1");
        assert_eq!(
            title.text.as_deref(),
            Some("The canvas for people who design by directing agents")
        );
        assert!(title.editable_text);
        let span = title.text_span.expect("text span");
        assert_eq!(
            artboard.html[span.start..span.end].trim(),
            "The canvas for people who design by directing agents"
        );
        assert_eq!(
            title.styles.get("font-size").map(String::as_str),
            Some("86px")
        );
        assert_eq!(
            title.styles.get("font-weight").map(String::as_str),
            Some("700")
        );
        // Inside the slide padding box (84px left, 72px top).
        assert!(
            title.rect.x >= 84.0 && title.rect.y >= 72.0,
            "{:?}",
            title.rect
        );
        assert!(
            title.rect.w > 100.0 && title.rect.h > 80.0,
            "{:?}",
            title.rect
        );

        // Inline <span> tags get fragment boxes.
        let tag = by_class(&hits, "hero-tag");
        assert!(tag.rect.w > 0.0 && tag.rect.h > 0.0, "{:?}", tag.rect);
    }

    #[test]
    fn hit_test_prefers_deepest_and_stack_is_ordered() {
        let artboard = cover();
        let hits = inspect_elements(&artboard);
        let title = by_class(&hits, "hero-title");
        let center = title.rect.center();

        let hit = hit_test(&artboard, center.x, center.y).expect("hit");
        assert_eq!(hit.node_id, title.node_id);
        assert_eq!(hit.selector, title.selector);

        let stack = hit_test_stack(&artboard, center.x, center.y);
        let tags: Vec<_> = stack.iter().map(|h| h.tag.as_str()).collect();
        assert_eq!(tags.first(), Some(&"h1"));
        assert_eq!(&tags[tags.len() - 2..], &["body", "html"]);
        let slide_pos = stack
            .iter()
            .position(|h| h.classes.iter().any(|c| c == "slide"))
            .expect("slide in stack");
        let hero_pos = stack
            .iter()
            .position(|h| h.classes.iter().any(|c| c == "hero"))
            .expect("hero in stack");
        assert!(hero_pos < slide_pos, "deeper elements come first: {tags:?}");

        // A point inside the slide padding hits the slide, not <body>/<html>.
        let hit = hit_test(&artboard, 20.0, 20.0).expect("hit");
        assert!(hit.classes.iter().any(|c| c == "slide"), "{hit:?}");

        // Outside the artboard nothing is hit.
        assert!(hit_test(&artboard, 5000.0, 5000.0).is_none());
    }

    #[test]
    fn find_by_selector_and_node_id_roundtrip() {
        let artboard = cover();
        let hits = inspect_elements(&artboard);
        let metric = by_class(&hits, "metric-lbl");

        let found = find_element_by_selector(&artboard, &metric.selector).expect("by selector");
        assert_eq!(found.node_id, metric.node_id);
        assert_eq!(found.byte_span, metric.byte_span);

        // Plain CSS that only Blitz's selector engine understands still resolves.
        let found = find_element_by_selector(&artboard, ".hero-tags > span:last-child")
            .expect("css fallback");
        assert_eq!(found.text.as_deref(), Some("Mac & iPad"));

        let again = find_element_by_node_id(&artboard, metric.node_id).expect("by node id");
        assert_eq!(again, *metric);
        assert!(find_element_by_node_id(&artboard, usize::MAX).is_none());
        assert!(find_element_by_selector(&artboard, "").is_none());
    }

    #[test]
    fn hidden_and_clipped_elements_are_not_hit() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0 }
            .clip { width: 100px; height: 100px; overflow: hidden }
            .big { width: 300px; height: 300px }
            .gone { display: none }
            .ghost { visibility: hidden; position: absolute; left: 400px; top: 0; width: 50px; height: 50px }
        </style></head><body>
          <div class="clip"><div class="big">x</div></div>
          <div class="gone"><p>never</p></div>
          <div class="ghost"></div>
        </body></html>"#;
        let artboard = ArtboardDoc::from_html(html.to_string(), None, [800, 600], 1.0).unwrap();

        let hit = hit_test(&artboard, 150.0, 50.0).expect("body still hit");
        assert_eq!(
            hit.tag, "body",
            "clipped overflow must not be hittable: {hit:?}"
        );
        let hit = hit_test(&artboard, 50.0, 50.0).expect("hit");
        assert!(hit.classes.iter().any(|c| c == "big"), "{hit:?}");
        let hit = hit_test(&artboard, 410.0, 10.0).expect("hit");
        assert_eq!(
            hit.tag, "body",
            "visibility:hidden must not be hittable: {hit:?}"
        );

        let hits = inspect_elements(&artboard);
        let gone = by_class(&hits, "gone");
        assert_eq!(gone.styles.get("display").map(String::as_str), Some("none"));
        assert_eq!(gone.rect, Rect::default());
        assert!(
            hits.iter()
                .any(|h| h.tag == "p" && h.rect == Rect::default())
        );
    }

    #[test]
    fn every_deck_element_maps_to_its_own_source_bytes() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        for name in [
            "01-cover.html",
            "02-overview.html",
            "03-agents.html",
            "04-features.html",
        ] {
            let artboard = ArtboardDoc::from_file(&dir.join(name), DEFAULT_VIEWPORT, 1.0).unwrap();
            let hits = inspect_elements(&artboard);
            assert!(
                hits.iter().filter(|h| h.line > 0).count() >= hits.len() - 2,
                "{name}: most elements are source-mapped"
            );
            for hit in hits.iter().filter(|h| h.line > 0) {
                let source = &artboard.html[hit.byte_span.start..hit.byte_span.end];
                assert!(
                    source.starts_with(&format!("<{}", hit.tag)),
                    "{name}: {} maps to {:?}",
                    hit.selector,
                    &source[..source.len().min(40)]
                );
                if let Some(id) = &hit.id_attr {
                    assert!(source.contains(id.as_str()), "{name}: id {id}");
                }
                // Plain (entity-free) direct text must be exactly what the text span covers.
                if let (Some(span), Some(text)) = (hit.text_span, hit.text.as_deref())
                    && !text.contains(['&', '<', '>'])
                {
                    let in_source = collapse_whitespace(&artboard.html[span.start..span.end]);
                    assert!(
                        text.contains(&in_source),
                        "{name}: {} text {text:?} vs source {in_source:?}",
                        hit.selector
                    );
                }
            }
        }
    }

    #[test]
    fn dom_selector_fallback_escapes() {
        assert_eq!(css_escape("hero-title"), "hero-title");
        assert_eq!(css_escape("1col"), "\\31 col");
        assert_eq!(css_escape("a:b"), "a\\:b");
        assert_eq!(css_escape("слайд"), "слайд");
    }
}
