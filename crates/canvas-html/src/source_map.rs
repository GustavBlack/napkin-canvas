//! Lossless byte-span source map for HTML artboards.
//!
//! [`SourceMap::parse`] tokenizes an HTML document *without* building a DOM and
//! records, for every element, the exact UTF-8 byte ranges of the whole element,
//! its opening tag, its `style` attribute and its primary direct text run, plus a
//! stable CSS-like selector and the 1-based source line. Those spans drive the
//! surgical write-back in [`crate::patch`]: an edit splices only the bytes it owns,
//! so agent formatting stays untouched and git diffs stay one line long.
//!
//! Every structural character in HTML is ASCII, so the tokenizer scans bytes and
//! only ever cuts at ASCII positions. Each span it produces therefore lies on a
//! UTF-8 character boundary, even in the middle of Cyrillic or emoji text.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;

use canvas_model::types::ByteSpan;
use serde::{Deserialize, Serialize};

/// HTML void elements: they never have content or a closing tag.
pub const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Elements whose content is raw text that is never scanned for tags.
pub(crate) const RAW_TEXT_ELEMENTS: &[&str] =
    &["script", "style", "xmp", "iframe", "noembed", "noframes"];

/// Elements whose content is escapable raw text: entities decode, tags do not.
const RCDATA_ELEMENTS: &[&str] = &["title", "textarea"];

/// Elements (and their descendants) whose text is never user-editable slide copy.
const NON_EDITABLE_CONTEXT: &[&str] = &["head", "style", "script", "title", "template"];

/// Elements whose whitespace is significant, so previews must not collapse it.
const PRESERVE_WS_ELEMENTS: &[&str] = &["pre", "textarea", "listing", "plaintext"];

/// Document-structure elements where generated selector chains stop.
const STRUCTURAL_ELEMENTS: &[&str] = &["html", "head", "body"];

/// Maximum number of classes spelled out in one selector segment.
const MAX_SELECTOR_CLASSES: usize = 3;

/// Start tags that implicitly close an open `<p>` in button scope.
const P_CLOSERS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "dd",
    "dt",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "search",
    "section",
    "summary",
    "table",
    "ul",
    "listing",
    "plaintext",
];

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

const BUTTON_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "button",
];
const LIST_ITEM_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "ol", "ul",
    "menu",
];
const DEFINITION_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template", "dl",
];
const ROW_SCOPE: &[&str] = &["html", "table", "template", "tbody", "thead", "tfoot"];
const CELL_SCOPE: &[&str] = &["html", "table", "template", "tr"];
const TABLE_SCOPE: &[&str] = &["html", "table", "template"];

/// One HTML element with exact byte spans into the source text it was parsed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceElement {
    /// Preorder element index (position in [`SourceMap::elements`]).
    pub index: usize,
    /// Index of the parent element, `None` for top-level elements.
    pub parent: Option<usize>,
    /// Lowercased tag name.
    pub tag: String,
    /// Value of the first `id` attribute (entity-decoded).
    pub id_attr: Option<String>,
    /// Whitespace-separated values of the first `class` attribute (entity-decoded).
    pub classes: Vec<String>,
    /// 1-based position among sibling elements with the same tag.
    pub nth_of_type: usize,
    /// Unique CSS-like selector, e.g. `div.slide > div.header-block > h1.h2` or `#hero`.
    pub selector: String,
    /// Whole element: `<tag ...>...</tag>`, `<tag .../>` or a void `<tag ...>`.
    pub byte_span: ByteSpan,
    /// Opening tag only: `<tag ...>`.
    pub open_tag_span: ByteSpan,
    /// Byte index of the opening tag's closing `>` (or of the `/` in `/>`).
    pub open_tag_insert_pos: usize,
    /// Value *inside* the quotes of `style="..."` / `style='...'`.
    pub style_attr_span: Option<ByteSpan>,
    /// The whole `style="..."` attribute, name and quotes included.
    pub style_attr_full_span: Option<ByteSpan>,
    /// Primary direct text run (whitespace-trimmed) owned by this element.
    pub text_span: Option<ByteSpan>,
    /// Entity-decoded, whitespace-normalized text of `text_span`.
    pub text_preview: Option<String>,
    /// 1-based line number of the opening `<tag`.
    pub line: usize,
    /// True when the element owns non-empty direct text outside `<head>`/`<style>`/`<script>`/`<title>`.
    pub editable_text: bool,
}

/// Byte-exact element map of an HTML document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMap {
    /// All elements in document (preorder) order; `elements[i].index == i`.
    pub elements: Vec<SourceElement>,
}

impl SourceMap {
    /// Parses `html` into a lossless element map.
    ///
    /// Handles `<!doctype>`, comments, CDATA, raw `<style>`/`<script>`, RCDATA
    /// `<title>`/`<textarea>`, inline `<svg>`/`<math>` with self-closing children,
    /// void elements, quoted attributes containing `>`, implicitly closed `<p>`,
    /// `<li>`, table cells, and unclosed elements at end of file. Parsing never
    /// fails: malformed input yields the best-effort map a browser would roughly build.
    pub fn parse(html: &str) -> Self {
        let mut parser = Parser::new(html);
        parser.run();
        parser.finish()
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// True when the document has no elements.
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Element by preorder index.
    pub fn get(&self, index: usize) -> Option<&SourceElement> {
        self.elements.get(index)
    }

    /// Direct child elements of `index`, in document order.
    pub fn children(&self, index: usize) -> impl Iterator<Item = &SourceElement> + '_ {
        self.elements
            .iter()
            .filter(move |e| e.parent == Some(index))
    }

    /// First element (document order) matching `selector`.
    ///
    /// Accepts any selector stored in [`SourceElement::selector`] verbatim, plus
    /// `#id`, `.class`, `tag`, `*`, compound `tag.a.b#id`, pseudo-classes
    /// `:nth-of-type(N)`, `:nth-last-of-type(N)`, `:nth-child(N)`, `:nth-last-child(N)`,
    /// `:first-child`, `:last-child`, `:only-child`, `:first-of-type`,
    /// `:last-of-type`, `:only-of-type`, descendant (` `) and child (`>`)
    /// combinators, and comma-separated selector lists.
    pub fn find_by_selector(&self, selector: &str) -> Option<&SourceElement> {
        let selector = selector.trim();
        if selector.is_empty() {
            return None;
        }
        if let Some(found) = self.elements.iter().find(|e| e.selector == selector) {
            return Some(found);
        }
        let list = parse_selector_list(selector)?;
        let tree = Tree::build(&self.elements);
        (0..self.elements.len())
            .find(|&i| {
                list.iter()
                    .any(|s| matches_complex(s, i, &self.elements, &tree))
            })
            .map(|i| &self.elements[i])
    }

    /// Every element matching `selector`, in document order (empty if it does not parse).
    pub fn select_all(&self, selector: &str) -> Vec<&SourceElement> {
        let Some(list) = parse_selector_list(selector.trim()) else {
            return Vec::new();
        };
        let tree = Tree::build(&self.elements);
        (0..self.elements.len())
            .filter(|&i| {
                list.iter()
                    .any(|s| matches_complex(s, i, &self.elements, &tree))
            })
            .map(|i| &self.elements[i])
            .collect()
    }

    /// Element owning `span`.
    ///
    /// Tries, in order: an exact element span, an exact opening-tag / text / style
    /// span, then the innermost element whose `byte_span` contains `span`.
    pub fn find_by_byte_span(&self, span: ByteSpan) -> Option<&SourceElement> {
        if let Some(e) = self.elements.iter().find(|e| e.byte_span == span) {
            return Some(e);
        }
        if let Some(e) = self.elements.iter().find(|e| {
            e.open_tag_span == span
                || e.text_span == Some(span)
                || e.style_attr_span == Some(span)
                || e.style_attr_full_span == Some(span)
        }) {
            return Some(e);
        }
        self.elements
            .iter()
            .filter(|e| e.byte_span.start <= span.start && span.end <= e.byte_span.end)
            .min_by_key(|e| (e.byte_span.len(), std::cmp::Reverse(e.index)))
    }

    /// Innermost element whose `byte_span` contains `offset`.
    pub fn element_at_offset(&self, offset: usize) -> Option<&SourceElement> {
        self.elements
            .iter()
            .filter(|e| e.byte_span.start <= offset && offset < e.byte_span.end)
            .min_by_key(|e| (e.byte_span.len(), std::cmp::Reverse(e.index)))
    }

    /// Best source element for a DOM node described by a renderer (e.g. Blitz).
    ///
    /// Only elements with the same tag qualify. Candidates are scored by `id`
    /// (decisive), class-set overlap, `text_hint` against [`SourceElement::text_preview`]
    /// (whitespace-insensitive), and `nth_tag_occurrence`, the node's **0-based**
    /// index among all elements with this tag in document order (head and SVG
    /// internals included, matching `hit_test`). Ties go to the earliest element.
    pub fn find_best_match(
        &self,
        tag: &str,
        id: Option<&str>,
        classes: &[String],
        text_hint: Option<&str>,
        nth_tag_occurrence: Option<usize>,
    ) -> Option<&SourceElement> {
        let hint = text_hint.map(collapse_ws).filter(|h| !h.is_empty());
        let mut seen = 0usize;
        let mut best: Option<(f64, usize)> = None;
        for (i, e) in self.elements.iter().enumerate() {
            if !e.tag.eq_ignore_ascii_case(tag) {
                continue;
            }
            let occurrence = seen;
            seen += 1;
            let mut score = 0.0f64;
            match (id, e.id_attr.as_deref()) {
                (Some(want), Some(have)) if want == have => score += 100.0,
                (Some(_), Some(_)) => score -= 5.0,
                (Some(_), None) => score -= 1.0,
                (None, Some(_)) => score -= 0.5,
                (None, None) => {}
            }
            let shared = classes.iter().filter(|c| e.classes.contains(c)).count();
            let widest = classes.len().max(e.classes.len());
            if widest == 0 || (shared == classes.len() && shared == e.classes.len()) {
                score += 6.0;
            } else {
                score += 4.0 * shared as f64 / widest as f64;
            }
            if let (Some(h), Some(p)) = (hint.as_deref(), e.text_preview.as_deref()) {
                let p = collapse_ws(p);
                if p == h {
                    score += 8.0;
                } else if !p.is_empty() && (p.contains(h) || h.contains(p.as_str())) {
                    score += 3.0;
                }
            }
            if let Some(n) = nth_tag_occurrence {
                if n == occurrence {
                    score += 10.0;
                } else {
                    score -= 0.1 * (n.abs_diff(occurrence).min(10)) as f64;
                }
            }
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| &self.elements[i])
    }

    /// 1-based line number of byte `offset` in `html` (clamped to the document).
    pub fn line_of_offset(html: &str, offset: usize) -> usize {
        let end = offset.min(html.len());
        html.as_bytes()[..end]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1
    }
}

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

/// HTML whitespace: space, tab, LF, FF, CR.
pub(crate) fn is_html_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn trim_html_ws(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'))
}

/// Collapses runs of HTML whitespace into one space and trims the ends.
pub(crate) fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c') {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

/// Decodes HTML character references (`&amp;`, `&#1046;`, `&#x416;`, `&nbsp;`, ...).
///
/// Unknown named references are left verbatim.
pub fn decode_entities(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((decoded, len)) = char_ref_at(s, i)
        {
            out.push_str(&s[copied..i]);
            out.push_str(&decoded);
            i += len;
            copied = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&s[copied..]);
    Cow::Owned(out)
}

/// Decodes entities in a raw text run, optionally collapsing HTML whitespace runs
/// to single spaces (as rendering does), and trims HTML whitespace from both ends.
pub fn normalize_text(raw: &str, collapse_whitespace: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'&' {
            if let Some((decoded, len)) = char_ref_at(raw, i) {
                out.push_str(&raw[copied..i]);
                out.push_str(&decoded);
                i += len;
                copied = i;
                continue;
            }
        } else if collapse_whitespace && is_html_ws(b) {
            out.push_str(&raw[copied..i]);
            while i < bytes.len() && is_html_ws(bytes[i]) {
                i += 1;
            }
            out.push(' ');
            copied = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&raw[copied..]);
    trim_html_ws(&out).to_string()
}

/// Parses the character reference starting at `s[i] == '&'`.
///
/// Returns the decoded text and the byte length of the reference. Numeric
/// references may omit the trailing `;`; named references must include it.
pub(crate) fn char_ref_at(s: &str, i: usize) -> Option<(Cow<'static, str>, usize)> {
    let b = s.as_bytes();
    if b.get(i) != Some(&b'&') {
        return None;
    }
    if b.get(i + 1) == Some(&b'#') {
        let hex = matches!(b.get(i + 2), Some(b'x' | b'X'));
        let start = if hex { i + 3 } else { i + 2 };
        let mut j = start;
        while j < b.len()
            && (if hex {
                b[j].is_ascii_hexdigit()
            } else {
                b[j].is_ascii_digit()
            })
        {
            j += 1;
        }
        if j == start {
            return None;
        }
        let value =
            u32::from_str_radix(&s[start..j], if hex { 16 } else { 10 }).unwrap_or(u32::MAX);
        let c = match value {
            0 | 0xD800..=0xDFFF => '\u{FFFD}',
            v => char::from_u32(v).unwrap_or('\u{FFFD}'),
        };
        let end = if b.get(j) == Some(&b';') { j + 1 } else { j };
        return Some((Cow::Owned(c.to_string()), end - i));
    }
    let mut j = i + 1;
    while j < b.len() && j - i <= 32 && b[j].is_ascii_alphanumeric() {
        j += 1;
    }
    if j == i + 1 || b.get(j) != Some(&b';') {
        return None;
    }
    named_entity(&s[i + 1..j]).map(|d| (Cow::Borrowed(d), j + 1 - i))
}

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "hairsp" => "\u{200a}",
        "zwnj" => "\u{200c}",
        "zwj" => "\u{200d}",
        "lrm" => "\u{200e}",
        "rlm" => "\u{200f}",
        "shy" => "\u{ad}",
        "ndash" => "–",
        "mdash" => "—",
        "minus" => "−",
        "lsquo" => "‘",
        "rsquo" => "’",
        "sbquo" => "‚",
        "ldquo" => "“",
        "rdquo" => "”",
        "bdquo" => "„",
        "laquo" => "«",
        "raquo" => "»",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "hellip" => "…",
        "middot" => "·",
        "bull" => "•",
        "prime" => "′",
        "Prime" => "″",
        "dagger" => "†",
        "Dagger" => "‡",
        "permil" => "‰",
        "numero" => "№",
        "copy" | "COPY" => "©",
        "reg" | "REG" => "®",
        "trade" => "™",
        "deg" => "°",
        "plusmn" => "±",
        "times" => "×",
        "divide" => "÷",
        "frac12" => "½",
        "frac14" => "¼",
        "frac34" => "¾",
        "sup1" => "¹",
        "sup2" => "²",
        "sup3" => "³",
        "micro" => "µ",
        "para" => "¶",
        "sect" => "§",
        "cent" => "¢",
        "pound" => "£",
        "yen" => "¥",
        "euro" => "€",
        "curren" => "¤",
        "not" => "¬",
        "brvbar" => "¦",
        "iexcl" => "¡",
        "iquest" => "¿",
        "ordf" => "ª",
        "ordm" => "º",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "harr" => "↔",
        "lArr" => "⇐",
        "rArr" => "⇒",
        "hArr" => "⇔",
        "infin" => "∞",
        "ne" => "≠",
        "le" => "≤",
        "ge" => "≥",
        "asymp" => "≈",
        "check" => "✓",
        "cross" => "✗",
        "star" => "☆",
        "starf" => "★",
        "hearts" => "♥",
        "loz" => "◊",
        "agrave" => "à",
        "aacute" => "á",
        "acirc" => "â",
        "auml" => "ä",
        "aring" => "å",
        "ccedil" => "ç",
        "egrave" => "è",
        "eacute" => "é",
        "ecirc" => "ê",
        "euml" => "ë",
        "iacute" => "í",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "oacute" => "ó",
        "ouml" => "ö",
        "oslash" => "ø",
        "uacute" => "ú",
        "uuml" => "ü",
        "szlig" => "ß",
        "Auml" => "Ä",
        "Ouml" => "Ö",
        "Uuml" => "Ü",
        "Eacute" => "É",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

/// Parsed start (or end) tag.
struct Tag {
    /// Lowercased tag name.
    name: String,
    /// Byte index just past the closing `>`.
    end: usize,
    /// Byte index of `>` or of the `/` in `/>`.
    insert_pos: usize,
    /// Tag ended with `/>`.
    self_closing: bool,
    id: Option<String>,
    classes: Option<Vec<String>>,
    /// `(value span, full attribute span)` of the first `style` attribute.
    style: Option<(ByteSpan, ByteSpan)>,
}

enum Markup {
    /// A literal `<` that is plain text.
    Text,
    /// Comment, doctype, CDATA, processing instruction or bogus comment ending at the index.
    Skip(usize),
    EndTag,
    StartTag,
}

fn find_byte(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&b| b == needle)
}

fn find_seq(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn skip_to_gt(b: &[u8], from: usize) -> usize {
    match find_byte(b'>', b.get(from..).unwrap_or(&[])) {
        Some(off) => from + off + 1,
        None => b.len(),
    }
}

fn classify(b: &[u8], lt: usize) -> Markup {
    let len = b.len();
    match b.get(lt + 1) {
        Some(b'!') => {
            if b[lt..].starts_with(b"<!--") {
                let body = lt + 4;
                if b[body..].starts_with(b">") {
                    return Markup::Skip(body + 1);
                }
                if b[body..].starts_with(b"->") {
                    return Markup::Skip(body + 2);
                }
                return Markup::Skip(find_seq(b, body, b"-->").map_or(len, |p| p + 3));
            }
            if b.len() >= lt + 9 && b[lt..lt + 9].eq_ignore_ascii_case(b"<![cdata[") {
                return Markup::Skip(find_seq(b, lt + 9, b"]]>").map_or(len, |p| p + 3));
            }
            Markup::Skip(skip_to_gt(b, lt + 2))
        }
        Some(b'?') => Markup::Skip(skip_to_gt(b, lt + 2)),
        Some(b'/') => match b.get(lt + 2) {
            Some(c) if c.is_ascii_alphabetic() => Markup::EndTag,
            Some(b'>') => Markup::Skip(lt + 3),
            Some(_) => Markup::Skip(skip_to_gt(b, lt + 2)),
            None => Markup::Text,
        },
        Some(c) if c.is_ascii_alphabetic() => Markup::StartTag,
        _ => Markup::Text,
    }
}

/// Parses a tag whose name starts at `name_start`. Returns `None` when the
/// document ends inside the tag (browsers drop such a tag).
fn parse_tag(html: &str, name_start: usize) -> Option<Tag> {
    let b = html.as_bytes();
    let len = b.len();
    let mut i = name_start;
    while i < len && !is_html_ws(b[i]) && b[i] != b'/' && b[i] != b'>' {
        i += 1;
    }
    let mut tag = Tag {
        name: html[name_start..i].to_ascii_lowercase(),
        end: len,
        insert_pos: len,
        self_closing: false,
        id: None,
        classes: None,
        style: None,
    };
    loop {
        while i < len && (is_html_ws(b[i]) || (b[i] == b'/' && b.get(i + 1) != Some(&b'>'))) {
            i += 1;
        }
        if i >= len {
            return None;
        }
        if b[i] == b'>' {
            tag.insert_pos = i;
            tag.end = i + 1;
            return Some(tag);
        }
        if b[i] == b'/' {
            // Only reachable when followed by '>'.
            tag.insert_pos = i;
            tag.end = i + 2;
            tag.self_closing = true;
            return Some(tag);
        }
        // Attribute name; its first character may be '='.
        let name_from = i;
        i += 1;
        while i < len && !is_html_ws(b[i]) && b[i] != b'/' && b[i] != b'>' && b[i] != b'=' {
            i += 1;
        }
        let name_to = i;
        let mut j = i;
        while j < len && is_html_ws(b[j]) {
            j += 1;
        }
        let mut value: Option<ByteSpan> = None;
        let mut full_end = name_to;
        if j < len && b[j] == b'=' {
            j += 1;
            while j < len && is_html_ws(b[j]) {
                j += 1;
            }
            if j >= len {
                return None;
            }
            match b[j] {
                q @ (b'"' | b'\'') => {
                    let from = j + 1;
                    let to = from + find_byte(q, &b[from..])?;
                    value = Some(ByteSpan::new(from, to));
                    full_end = to + 1;
                    i = to + 1;
                }
                b'>' => {
                    value = Some(ByteSpan::new(j, j));
                    full_end = j;
                    i = j;
                }
                _ => {
                    let from = j;
                    while j < len && !is_html_ws(b[j]) && b[j] != b'>' {
                        j += 1;
                    }
                    value = Some(ByteSpan::new(from, j));
                    full_end = j;
                    i = j;
                }
            }
        }
        let attr = &html[name_from..name_to];
        let value_text = value.map(|v| &html[v.start..v.end]).unwrap_or("");
        if attr.eq_ignore_ascii_case("id") {
            if tag.id.is_none() {
                tag.id = Some(decode_entities(value_text).into_owned());
            }
        } else if attr.eq_ignore_ascii_case("class") {
            if tag.classes.is_none() {
                tag.classes = Some(
                    decode_entities(value_text)
                        .split([' ', '\t', '\n', '\r', '\x0c'])
                        .filter(|c| !c.is_empty())
                        .map(str::to_string)
                        .collect(),
                );
            }
        } else if attr.eq_ignore_ascii_case("style") && tag.style.is_none() {
            let full = ByteSpan::new(name_from, full_end);
            let value = value.unwrap_or(ByteSpan::new(name_to, name_to));
            tag.style = Some((value, full));
        }
    }
}

/// Finds the end tag closing a raw-text element. Returns `(close_start, close_end)`,
/// or `(len, len)` when the element runs to the end of the document.
fn find_raw_close(b: &[u8], from: usize, name: &str) -> (usize, usize) {
    let len = b.len();
    let mut pos = from;
    while let Some(p) = find_seq(b, pos, b"</") {
        let name_end = p + 2 + name.len();
        if name_end <= len
            && b[p + 2..name_end].eq_ignore_ascii_case(name.as_bytes())
            && (name_end == len || is_html_ws(b[name_end]) || matches!(b[name_end], b'/' | b'>'))
        {
            return (p, skip_to_gt(b, name_end));
        }
        pos = p + 2;
    }
    (len, len)
}

struct Parser<'a> {
    html: &'a str,
    elems: Vec<SourceElement>,
    best_run: Vec<Option<ByteSpan>>,
    foreign: Vec<bool>,
    stack: Vec<usize>,
}

impl<'a> Parser<'a> {
    fn new(html: &'a str) -> Self {
        Self {
            html,
            elems: Vec::new(),
            best_run: Vec::new(),
            foreign: Vec::new(),
            stack: Vec::new(),
        }
    }

    fn run(&mut self) {
        let html = self.html;
        let b = html.as_bytes();
        let len = b.len();
        let mut pos = 0;
        let mut text_start = 0;
        while pos < len {
            let Some(off) = find_byte(b'<', &b[pos..]) else {
                break;
            };
            let lt = pos + off;
            let next = match classify(b, lt) {
                Markup::Text => {
                    pos = lt + 1;
                    continue;
                }
                Markup::Skip(end) => {
                    self.add_text(text_start, lt);
                    end
                }
                Markup::EndTag => {
                    self.add_text(text_start, lt);
                    self.end_tag(lt)
                }
                Markup::StartTag => {
                    self.add_text(text_start, lt);
                    self.start_tag(lt)
                }
            };
            pos = next;
            text_start = next;
        }
        self.add_text(text_start, len);
        while let Some(e) = self.stack.pop() {
            self.elems[e].byte_span.end = len;
        }
    }

    fn start_tag(&mut self, lt: usize) -> usize {
        let len = self.html.len();
        let Some(tag) = parse_tag(self.html, lt + 1) else {
            return len;
        };
        let in_foreign = self.stack.last().is_some_and(|&p| self.foreign[p]);
        if !in_foreign {
            self.implicit_close(&tag.name, lt);
        }
        let parent = self.stack.last().copied();
        let foreign = in_foreign || tag.name == "svg" || tag.name == "math";
        let index = self.elems.len();
        let (style_attr_span, style_attr_full_span) = match tag.style {
            Some((value, full)) => (Some(value), Some(full)),
            None => (None, None),
        };
        self.elems.push(SourceElement {
            index,
            parent,
            tag: tag.name,
            id_attr: tag.id,
            classes: tag.classes.unwrap_or_default(),
            nth_of_type: 0,
            selector: String::new(),
            byte_span: ByteSpan::new(lt, tag.end),
            open_tag_span: ByteSpan::new(lt, tag.end),
            open_tag_insert_pos: tag.insert_pos,
            style_attr_span,
            style_attr_full_span,
            text_span: None,
            text_preview: None,
            line: 0,
            editable_text: false,
        });
        self.best_run.push(None);
        self.foreign.push(foreign);

        let html = self.html;
        let name = self.elems[index].tag.clone();
        let name = name.as_str();
        if (!foreign && VOID_ELEMENTS.contains(&name)) || (foreign && tag.self_closing) {
            return tag.end;
        }
        let raw = RAW_TEXT_ELEMENTS.contains(&name);
        let rcdata = !foreign && RCDATA_ELEMENTS.contains(&name);
        if raw || rcdata {
            let (close_start, close_end) = find_raw_close(html.as_bytes(), tag.end, name);
            if rcdata {
                self.consider_run(index, tag.end, close_start);
            }
            self.elems[index].byte_span.end = close_end;
            return close_end;
        }
        if !foreign && name == "plaintext" {
            self.consider_run(index, tag.end, len);
            self.elems[index].byte_span.end = len;
            return len;
        }
        self.stack.push(index);
        tag.end
    }

    fn end_tag(&mut self, lt: usize) -> usize {
        let Some(tag) = parse_tag(self.html, lt + 2) else {
            return self.html.len();
        };
        if tag.name != "br"
            && let Some(k) = self
                .stack
                .iter()
                .rposition(|&e| self.elems[e].tag == tag.name)
        {
            self.pop_to(k + 1, lt);
            let e = self.stack[k];
            self.stack.truncate(k);
            self.elems[e].byte_span.end = tag.end;
        }
        tag.end
    }

    /// Pops elements until the stack has `depth` entries, closing them at `at`.
    fn pop_to(&mut self, depth: usize, at: usize) {
        while self.stack.len() > depth {
            if let Some(e) = self.stack.pop() {
                self.elems[e].byte_span.end = at;
            }
        }
    }

    fn close_in_scope(&mut self, targets: &[&str], at: usize, boundaries: &[&str]) {
        for k in (0..self.stack.len()).rev() {
            let e = self.stack[k];
            let tag = self.elems[e].tag.as_str();
            if targets.contains(&tag) {
                self.pop_to(k, at);
                return;
            }
            if boundaries.contains(&tag) || self.foreign[e] {
                return;
            }
        }
    }

    fn close_top(&mut self, targets: &[&str], at: usize) {
        if let Some(&top) = self.stack.last()
            && targets.contains(&self.elems[top].tag.as_str())
        {
            self.stack.pop();
            self.elems[top].byte_span.end = at;
        }
    }

    /// Optional end tags implied by a new start tag (simplified HTML tree construction).
    fn implicit_close(&mut self, name: &str, at: usize) {
        if P_CLOSERS.contains(&name) {
            self.close_in_scope(&["p"], at, BUTTON_SCOPE);
        }
        match name {
            "li" => self.close_in_scope(&["li"], at, LIST_ITEM_SCOPE),
            "dt" | "dd" => self.close_in_scope(&["dt", "dd"], at, DEFINITION_SCOPE),
            "option" => self.close_top(&["option"], at),
            "optgroup" => {
                self.close_top(&["option"], at);
                self.close_top(&["optgroup"], at);
            }
            "tr" => self.close_in_scope(&["tr"], at, ROW_SCOPE),
            "td" | "th" => self.close_in_scope(&["td", "th"], at, CELL_SCOPE),
            "tbody" | "thead" | "tfoot" => {
                self.close_in_scope(&["tbody", "thead", "tfoot"], at, TABLE_SCOPE)
            }
            _ if HEADINGS.contains(&name) => self.close_top(HEADINGS, at),
            _ => {}
        }
    }

    fn add_text(&mut self, start: usize, end: usize) {
        if start < end
            && let Some(&top) = self.stack.last()
        {
            self.consider_run(top, start, end);
        }
    }

    /// Records `[start, end)` (trimmed) as the element's primary text if it is the longest run so far.
    fn consider_run(&mut self, elem: usize, mut start: usize, mut end: usize) {
        let b = self.html.as_bytes();
        while start < end && is_html_ws(b[start]) {
            start += 1;
        }
        while end > start && is_html_ws(b[end - 1]) {
            end -= 1;
        }
        if start < end && self.best_run[elem].is_none_or(|r| end - start > r.len()) {
            self.best_run[elem] = Some(ByteSpan::new(start, end));
        }
    }

    fn finish(self) -> SourceMap {
        let Parser {
            html,
            mut elems,
            best_run,
            ..
        } = self;
        let n = elems.len();
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(
                html.bytes()
                    .enumerate()
                    .filter(|&(_, b)| b == b'\n')
                    .map(|(i, _)| i + 1),
            )
            .collect();
        let tree = Tree::build(&elems);
        let mut non_editable = vec![false; n];
        let mut keep_ws = vec![false; n];
        for i in 0..n {
            let (inherited_non_editable, inherited_keep_ws) = elems[i]
                .parent
                .map_or((false, false), |p| (non_editable[p], keep_ws[p]));
            let tag = elems[i].tag.as_str();
            non_editable[i] = inherited_non_editable || NON_EDITABLE_CONTEXT.contains(&tag);
            keep_ws[i] = inherited_keep_ws || PRESERVE_WS_ELEMENTS.contains(&tag);
            let e = &mut elems[i];
            e.nth_of_type = tree.nth_of_type[i];
            let start = e.byte_span.start;
            e.line = line_starts.partition_point(|&s| s <= start);
            if let Some(run) = best_run[i] {
                let preview = normalize_text(&html[run.start..run.end], !keep_ws[i]);
                if !preview.is_empty() {
                    e.text_span = Some(run);
                    e.text_preview = Some(preview);
                    e.editable_text = !non_editable[i];
                }
            }
        }
        let selectors = build_selectors(&elems, &tree);
        for (e, selector) in elems.iter_mut().zip(selectors) {
            e.selector = selector;
        }
        SourceMap { elements: elems }
    }
}

// ---------------------------------------------------------------------------
// Tree indexes
// ---------------------------------------------------------------------------

struct Tree {
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    child_pos: Vec<usize>,
    sibling_count: Vec<usize>,
    nth_of_type: Vec<usize>,
    type_count: Vec<usize>,
}

impl Tree {
    fn build(elems: &[SourceElement]) -> Self {
        let n = elems.len();
        let mut children = vec![Vec::new(); n];
        let mut roots = Vec::new();
        for (i, e) in elems.iter().enumerate() {
            match e.parent {
                Some(p) if p < n => children[p].push(i),
                _ => roots.push(i),
            }
        }
        let mut tree = Tree {
            children,
            roots,
            child_pos: vec![0; n],
            sibling_count: vec![0; n],
            nth_of_type: vec![0; n],
            type_count: vec![0; n],
        };
        let groups: Vec<Vec<usize>> = std::iter::once(tree.roots.clone())
            .chain(tree.children.iter().cloned())
            .collect();
        for sibs in &groups {
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for (k, &c) in sibs.iter().enumerate() {
                tree.child_pos[c] = k + 1;
                tree.sibling_count[c] = sibs.len();
                let count = counts.entry(elems[c].tag.as_str()).or_insert(0);
                *count += 1;
                tree.nth_of_type[c] = *count;
            }
            for &c in sibs {
                tree.type_count[c] = counts[elems[c].tag.as_str()];
            }
        }
        tree
    }

    fn siblings(&self, elems: &[SourceElement], i: usize) -> &[usize] {
        match elems[i].parent {
            Some(p) if p < self.children.len() => &self.children[p],
            _ => &self.roots,
        }
    }
}

// ---------------------------------------------------------------------------
// Selector generation
// ---------------------------------------------------------------------------

/// Escapes `s` as a CSS identifier.
fn css_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (k, c) in s.chars().enumerate() {
        let leading_digit = c.is_ascii_digit() && (k == 0 || (k == 1 && s.starts_with('-')));
        if leading_digit || c.is_ascii_control() {
            let _ = write!(out, "\\{:x} ", c as u32);
        } else if c.is_ascii() && !(c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    if out == "-" {
        out = "\\-".to_string();
    }
    out
}

fn build_selectors(elems: &[SourceElement], tree: &Tree) -> Vec<String> {
    let n = elems.len();
    let mut id_counts: HashMap<&str, usize> = HashMap::new();
    let mut by_tag: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in elems.iter().enumerate() {
        if let Some(id) = e.id_attr.as_deref().filter(|id| !id.is_empty()) {
            *id_counts.entry(id).or_default() += 1;
        }
        by_tag.entry(e.tag.as_str()).or_default().push(i);
    }
    let unique_id = |i: usize| -> Option<String> {
        elems[i]
            .id_attr
            .as_deref()
            .filter(|id| !id.is_empty() && id_counts.get(id) == Some(&1))
            .map(|id| format!("#{}", css_ident(id)))
    };
    let is_unique = |chain: &[String], i: usize| -> bool {
        let selector = chain.iter().rev().cloned().collect::<Vec<_>>().join(" > ");
        let Some(list) = parse_selector_list(&selector) else {
            return false;
        };
        let candidates = by_tag
            .get(elems[i].tag.as_str())
            .map_or(&[][..], Vec::as_slice);
        let mut hits = 0;
        for &c in candidates {
            if list.iter().any(|s| matches_complex(s, c, elems, tree)) {
                hits += 1;
                if hits > 1 || c != i {
                    return false;
                }
            }
        }
        hits == 1
    };
    let segments: Vec<String> = (0..n).map(|i| segment(elems, tree, i)).collect();

    (0..n)
        .map(|i| {
            if let Some(anchor) = unique_id(i) {
                return anchor;
            }
            let mut chain = vec![segments[i].clone()];
            let mut cur = elems[i].parent;
            while let Some(p) = cur.filter(|&p| p < n) {
                if let Some(anchor) = unique_id(p) {
                    chain.push(anchor);
                    break;
                }
                if STRUCTURAL_ELEMENTS.contains(&elems[p].tag.as_str()) && is_unique(&chain, i) {
                    break;
                }
                chain.push(segments[p].clone());
                cur = elems[p].parent;
            }
            chain.reverse();
            chain.join(" > ")
        })
        .collect()
}

/// `tag.class1.class2[:nth-of-type(N)]`, with `:nth-of-type` only when siblings are ambiguous.
fn segment(elems: &[SourceElement], tree: &Tree, i: usize) -> String {
    let e = &elems[i];
    let mut classes: Vec<&String> = Vec::new();
    for c in &e.classes {
        if !classes.contains(&c) {
            classes.push(c);
        }
        if classes.len() == MAX_SELECTOR_CLASSES {
            break;
        }
    }
    let mut out = css_ident(&e.tag);
    for c in &classes {
        out.push('.');
        out.push_str(&css_ident(c));
    }
    let ambiguous = tree.siblings(elems, i).iter().any(|&j| {
        j != i && elems[j].tag == e.tag && classes.iter().all(|c| elems[j].classes.contains(c))
    });
    if ambiguous {
        let _ = write!(out, ":nth-of-type({})", tree.nth_of_type[i]);
    }
    out
}

// ---------------------------------------------------------------------------
// Selector parsing & matching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pseudo {
    NthOfType(usize),
    NthLastOfType(usize),
    NthChild(usize),
    NthLastChild(usize),
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
}

#[derive(Debug, Clone, Default)]
struct Compound {
    tag: Option<String>,
    ids: Vec<String>,
    classes: Vec<String>,
    pseudos: Vec<Pseudo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Child,
    Descendant,
}

#[derive(Debug, Clone)]
struct ComplexSelector {
    parts: Vec<Compound>,
    /// `combinators[k]` sits between `parts[k]` and `parts[k + 1]`.
    combinators: Vec<Combinator>,
}

fn skip_ws(c: &[char], i: &mut usize) -> bool {
    let start = *i;
    while c.get(*i).is_some_and(|ch| ch.is_whitespace()) {
        *i += 1;
    }
    *i > start
}

fn parse_selector_list(input: &str) -> Option<Vec<ComplexSelector>> {
    let c: Vec<char> = input.chars().collect();
    let mut i = 0;
    skip_ws(&c, &mut i);
    if i >= c.len() {
        return None;
    }
    let mut list = Vec::new();
    let mut parts = Vec::new();
    let mut combinators = Vec::new();
    loop {
        parts.push(parse_compound(&c, &mut i)?);
        let had_ws = skip_ws(&c, &mut i);
        match c.get(i) {
            None => break,
            Some('>') => {
                i += 1;
                skip_ws(&c, &mut i);
                combinators.push(Combinator::Child);
            }
            Some(',') => {
                i += 1;
                skip_ws(&c, &mut i);
                list.push(ComplexSelector {
                    parts: std::mem::take(&mut parts),
                    combinators: std::mem::take(&mut combinators),
                });
            }
            Some(_) if had_ws => combinators.push(Combinator::Descendant),
            Some(_) => return None,
        }
    }
    list.push(ComplexSelector { parts, combinators });
    Some(list)
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii()
}

fn parse_compound(c: &[char], i: &mut usize) -> Option<Compound> {
    let start = *i;
    let mut out = Compound::default();
    match c.get(*i) {
        Some('*') => *i += 1,
        Some(&ch) if is_ident_char(ch) || ch == '\\' => {
            out.tag = Some(parse_ident(c, i)?.to_ascii_lowercase());
        }
        _ => {}
    }
    loop {
        match c.get(*i) {
            Some('#') => {
                *i += 1;
                out.ids.push(parse_ident(c, i)?);
            }
            Some('.') => {
                *i += 1;
                out.classes.push(parse_ident(c, i)?);
            }
            Some(':') => {
                *i += 1;
                out.pseudos.push(parse_pseudo(c, i)?);
            }
            _ => break,
        }
    }
    (*i > start).then_some(out)
}

fn parse_ident(c: &[char], i: &mut usize) -> Option<String> {
    let mut out = String::new();
    while let Some(&ch) = c.get(*i) {
        if ch == '\\' {
            *i += 1;
            let mut hex = String::new();
            while hex.len() < 6 && c.get(*i).is_some_and(|h| h.is_ascii_hexdigit()) {
                hex.push(c[*i]);
                *i += 1;
            }
            if hex.is_empty() {
                out.push(*c.get(*i)?);
                *i += 1;
            } else {
                let v = u32::from_str_radix(&hex, 16).ok()?;
                out.push(
                    char::from_u32(v)
                        .filter(|&x| x != '\0')
                        .unwrap_or('\u{FFFD}'),
                );
                if c.get(*i).is_some_and(|w| w.is_whitespace()) {
                    *i += 1;
                }
            }
        } else if is_ident_char(ch) {
            out.push(ch);
            *i += 1;
        } else {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn parse_pseudo(c: &[char], i: &mut usize) -> Option<Pseudo> {
    let name = parse_ident(c, i)?.to_ascii_lowercase();
    let arg = if c.get(*i) == Some(&'(') {
        *i += 1;
        let from = *i;
        while c.get(*i).is_some_and(|&ch| ch != ')') {
            *i += 1;
        }
        if c.get(*i) != Some(&')') {
            return None;
        }
        let text: String = c[from..*i].iter().collect();
        *i += 1;
        Some(text.trim().parse::<usize>().ok().filter(|&n| n > 0)?)
    } else {
        None
    };
    Some(match (name.as_str(), arg) {
        ("nth-of-type", Some(n)) => Pseudo::NthOfType(n),
        ("nth-last-of-type", Some(n)) => Pseudo::NthLastOfType(n),
        ("nth-child", Some(n)) => Pseudo::NthChild(n),
        ("nth-last-child", Some(n)) => Pseudo::NthLastChild(n),
        ("first-child", None) => Pseudo::FirstChild,
        ("last-child", None) => Pseudo::LastChild,
        ("only-child", None) => Pseudo::OnlyChild,
        ("first-of-type", None) => Pseudo::FirstOfType,
        ("last-of-type", None) => Pseudo::LastOfType,
        ("only-of-type", None) => Pseudo::OnlyOfType,
        _ => return None,
    })
}

fn matches_compound(c: &Compound, i: usize, elems: &[SourceElement], tree: &Tree) -> bool {
    let e = &elems[i];
    if c.tag
        .as_deref()
        .is_some_and(|t| !e.tag.eq_ignore_ascii_case(t))
    {
        return false;
    }
    if c.ids
        .iter()
        .any(|id| e.id_attr.as_deref() != Some(id.as_str()))
    {
        return false;
    }
    if c.classes.iter().any(|cls| !e.classes.contains(cls)) {
        return false;
    }
    let (pos, count) = (tree.child_pos[i], tree.sibling_count[i]);
    let (nth, of_type) = (tree.nth_of_type[i], tree.type_count[i]);
    c.pseudos.iter().all(|p| match *p {
        Pseudo::NthOfType(n) => nth == n,
        Pseudo::NthLastOfType(n) => of_type + 1 - nth == n,
        Pseudo::NthChild(n) => pos == n,
        Pseudo::NthLastChild(n) => count + 1 - pos == n,
        Pseudo::FirstChild => pos == 1,
        Pseudo::LastChild => pos == count,
        Pseudo::OnlyChild => count == 1,
        Pseudo::FirstOfType => nth == 1,
        Pseudo::LastOfType => nth == of_type,
        Pseudo::OnlyOfType => of_type == 1,
    })
}

fn matches_complex(s: &ComplexSelector, i: usize, elems: &[SourceElement], tree: &Tree) -> bool {
    !s.parts.is_empty() && match_part(s, s.parts.len() - 1, i, elems, tree)
}

fn match_part(
    s: &ComplexSelector,
    k: usize,
    i: usize,
    elems: &[SourceElement],
    tree: &Tree,
) -> bool {
    if !matches_compound(&s.parts[k], i, elems, tree) {
        return false;
    }
    if k == 0 {
        return true;
    }
    let parent_of = |x: usize| elems[x].parent.filter(|&p| p < elems.len());
    match s.combinators[k - 1] {
        Combinator::Child => parent_of(i).is_some_and(|p| match_part(s, k - 1, p, elems, tree)),
        Combinator::Descendant => {
            let mut ancestor = parent_of(i);
            while let Some(a) = ancestor {
                if match_part(s, k - 1, a, elems, tree) {
                    return true;
                }
                ancestor = parent_of(a);
            }
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const OVERVIEW: &str = include_str!("../../../examples/demo-deck/02-overview.html");
    const DECK: [&str; 4] = [
        include_str!("../../../examples/demo-deck/01-cover.html"),
        include_str!("../../../examples/demo-deck/02-overview.html"),
        include_str!("../../../examples/demo-deck/03-agents.html"),
        include_str!("../../../examples/demo-deck/04-features.html"),
    ];

    fn slice(html: &str, span: ByteSpan) -> &str {
        &html[span.start..span.end]
    }

    fn text_of<'m>(map: &'m SourceMap, selector: &str) -> &'m str {
        map.find_by_selector(selector)
            .unwrap_or_else(|| panic!("no match for {selector}"))
            .text_preview
            .as_deref()
            .unwrap_or_else(|| panic!("no text for {selector}"))
    }

    #[test]
    fn overview_heading_spans_selector_and_line() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = map.find_by_selector("h1.h2").expect("h1");
        assert_eq!(h1.tag, "h1");
        assert_eq!(h1.selector, "div.slide > div.header-block > h1.h2");
        assert_eq!(
            h1.text_preview.as_deref(),
            Some("Napkin Canvas — one board for you and your agents")
        );
        assert_eq!(
            slice(OVERVIEW, h1.text_span.unwrap()),
            "Napkin Canvas — one board for you and your agents"
        );
        assert_eq!(
            slice(OVERVIEW, h1.byte_span),
            "<h1 class=\"h2\">Napkin Canvas — one board for you and your agents</h1>"
        );
        assert_eq!(slice(OVERVIEW, h1.open_tag_span), "<h1 class=\"h2\">");
        assert_eq!(
            &OVERVIEW[h1.open_tag_insert_pos..h1.open_tag_insert_pos + 1],
            ">"
        );
        let expected_line = OVERVIEW
            .lines()
            .position(|l| l.contains("<h1 class=\"h2\">"))
            .unwrap()
            + 1;
        assert_eq!(h1.line, expected_line);
        assert!(h1.editable_text);
        assert_eq!(h1.nth_of_type, 1);
        assert_eq!(h1.style_attr_span, None);
    }

    #[test]
    fn every_span_is_on_char_boundaries_and_well_formed() {
        for html in DECK {
            let map = SourceMap::parse(html);
            assert!(map.len() > 20);
            for e in &map.elements {
                let spans = [
                    Some(e.byte_span),
                    Some(e.open_tag_span),
                    e.text_span,
                    e.style_attr_span,
                    e.style_attr_full_span,
                ];
                for span in spans.into_iter().flatten() {
                    assert!(span.start <= span.end && span.end <= html.len(), "{e:?}");
                    assert!(html.is_char_boundary(span.start) && html.is_char_boundary(span.end));
                }
                let whole = slice(html, e.byte_span);
                assert!(
                    whole
                        .to_ascii_lowercase()
                        .starts_with(&format!("<{}", e.tag)),
                    "{whole}"
                );
                assert!(whole.ends_with('>'), "{whole}");
                if !VOID_ELEMENTS.contains(&e.tag.as_str()) && !whole.ends_with("/>") {
                    assert!(
                        whole
                            .to_ascii_lowercase()
                            .ends_with(&format!("</{}>", e.tag)),
                        "{whole}"
                    );
                }
                assert!(
                    e.open_tag_span.start < e.open_tag_insert_pos
                        && e.open_tag_insert_pos < e.open_tag_span.end
                );
                if let Some(text) = e.text_span {
                    assert!(!slice(html, text).contains('<'));
                    assert!(e.byte_span.start < text.start && text.end <= e.byte_span.end);
                }
                if let Some(p) = e.parent {
                    let parent = &map.elements[p];
                    assert!(p < e.index);
                    assert!(
                        parent.byte_span.start < e.byte_span.start
                            && e.byte_span.end <= parent.byte_span.end
                    );
                }
            }
        }
    }

    #[test]
    fn every_generated_selector_round_trips_uniquely() {
        for html in DECK {
            let map = SourceMap::parse(html);
            for e in &map.elements {
                assert_eq!(
                    map.find_by_selector(&e.selector).map(|f| f.index),
                    Some(e.index)
                );
                // Match through the parser too (not just the exact-string fast path).
                let all = map.select_all(&e.selector);
                assert_eq!(all.len(), 1, "selector {:?} is ambiguous", e.selector);
                assert_eq!(all[0].index, e.index);
            }
        }
    }

    #[test]
    fn raw_style_head_and_title_are_not_editable() {
        let map = SourceMap::parse(OVERVIEW);
        let style = map.find_by_selector("style").unwrap();
        assert!(style.text_span.is_none() && !style.editable_text);
        assert!(slice(OVERVIEW, style.byte_span).ends_with("</style>"));
        // CSS text inside <style> never becomes elements.
        assert_eq!(map.select_all(".header-block").len(), 1);
        assert_eq!(map.find_by_selector(".header-block").unwrap().tag, "div");
        let title = map.find_by_selector("title").unwrap();
        assert_eq!(title.selector, "title");
        assert_eq!(
            title.text_preview.as_deref(),
            Some("02 · How you work with it")
        );
        assert!(!title.editable_text);
        let meta = map.find_by_selector("meta").unwrap();
        assert_eq!(
            slice(OVERVIEW, meta.byte_span),
            "<meta charset=\"utf-8\" />"
        );
        assert_eq!(
            &OVERVIEW[meta.open_tag_insert_pos..meta.open_tag_insert_pos + 2],
            "/>"
        );
        assert!(map.select_all("head *").iter().all(|e| !e.editable_text));
    }

    #[test]
    fn selector_queries_on_the_fixture() {
        let map = SourceMap::parse(OVERVIEW);
        assert_eq!(
            text_of(&map, "div.step-card:nth-of-type(2) div.step-title"),
            "Look"
        );
        assert_eq!(
            text_of(&map, "div.step-card:nth-of-type(2) > div > div.step-title"),
            "Look"
        );
        assert!(
            map.find_by_selector("div.step-card:nth-of-type(2) > div.step-title")
                .is_none()
        );
        assert_eq!(
            text_of(&map, ".step-card:nth-of-type(4) .step-desc"),
            "Type over a heading or nudge a box: a one-line diff."
        );
        assert_eq!(
            text_of(&map, ".header-block h1"),
            "Napkin Canvas — one board for you and your agents"
        );
        assert_eq!(text_of(&map, "span.nav-btn.active"), "Note");
        assert_eq!(text_of(&map, ".tablet-nav > span:nth-of-type(3)"), "Pen");
        assert_eq!(text_of(&map, ".tablet-nav > span:last-child"), "Text");
        assert_eq!(text_of(&map, "span.pill-accent"), "Edit this slide →");
        assert_eq!(text_of(&map, ".brand > span"), "Napkin Canvas");
        assert_eq!(text_of(&map, "p.lead, h1"), text_of(&map, "h1"));
        assert_eq!(map.select_all(".step-card").len(), 4);
        assert_eq!(map.select_all(".steps > div").len(), 4);
        assert_eq!(map.select_all("svg > rect").len(), 6);
        assert!(map.find_by_selector(".does-not-exist").is_none());
        assert!(map.find_by_selector("div >").is_none());
        assert!(map.find_by_selector("").is_none());

        let card = map.find_by_selector(".step-card:nth-of-type(2)").unwrap();
        assert_eq!(
            card.selector,
            "div.slide > div.split > div.steps > div.step-card:nth-of-type(2)"
        );
        let title = map
            .children(card.index)
            .nth(1)
            .and_then(|d| map.children(d.index).next())
            .unwrap();
        assert_eq!(title.text_preview.as_deref(), Some("Look"));
        assert_eq!(
            title.selector,
            "div.slide > div.split > div.steps > div.step-card:nth-of-type(2) > div:nth-of-type(2) > div.step-title"
        );
    }

    #[test]
    fn svg_self_closing_children_and_inline_styles() {
        let map = SourceMap::parse(OVERVIEW);
        let svg = map.find_by_selector("svg").unwrap();
        let kids: Vec<_> = map.children(svg.index).collect();
        assert_eq!(kids.len(), 7);
        assert!(
            kids.iter()
                .all(|k| slice(OVERVIEW, k.byte_span).ends_with("/>"))
        );
        assert_eq!(kids[6].tag, "circle");
        assert_eq!(
            kids[2].selector.rsplit(" > ").next(),
            Some("rect:nth-of-type(3)")
        );
        assert_eq!(
            &OVERVIEW[kids[0].open_tag_insert_pos..kids[0].open_tag_insert_pos + 2],
            "/>"
        );
        // The element after the svg is still a sibling, not swallowed by it.
        let nav = map.find_by_selector(".tablet-nav").unwrap();
        assert_eq!(nav.parent, svg.parent);

        let thumb = map
            .find_by_selector(".step-card:nth-of-type(3) .step-thumb")
            .unwrap();
        assert_eq!(
            slice(OVERVIEW, thumb.style_attr_span.unwrap()),
            "background: linear-gradient(135deg, #fcd34d, #b45309);"
        );
        assert_eq!(
            slice(OVERVIEW, thumb.style_attr_full_span.unwrap()),
            "style=\"background: linear-gradient(135deg, #fcd34d, #b45309);\""
        );
        assert!(thumb.text_span.is_none() && !thumb.editable_text);
    }

    #[test]
    fn tricky_markup_is_tokenized_losslessly() {
        let html = concat!(
            "<!DOCTYPE html>\n<!-- <div class=\"ghost\">not real</div> -->\n",
            "<div id=\"hero\" title=\"a > b\" data-x='1>2' class=\"card  big\">Привет, мир</div>\n",
            "<script>var s = \"<div class='fake'>\"; if (a < b) {}</script>\n",
            "<P CLASS=\"Up\">one<p>two</p>\n",
            "<ul><li>a<li>b</ul>\n",
            "<img src=x><br/><input value=\"q\">\n",
            "<svg><rect width=\"1\"/><g><circle r=\"2\"/></g></svg>\n",
            "<textarea>a <b> not a tag</textarea>\n",
            "<section><span>open at eof",
        );
        let map = SourceMap::parse(html);
        let hero = map.find_by_selector("#hero").unwrap();
        assert_eq!(hero.selector, "#hero");
        assert_eq!(hero.classes, vec!["card", "big"]);
        assert_eq!(hero.text_preview.as_deref(), Some("Привет, мир"));
        assert_eq!(slice(html, hero.text_span.unwrap()), "Привет, мир");
        assert_eq!(hero.line, 3);
        assert!(map.find_by_selector(".ghost").is_none());
        assert!(map.find_by_selector(".fake").is_none());
        let ps = map.select_all("p");
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].parent, ps[1].parent, "second <p> closes the first");
        assert_eq!(slice(html, ps[0].byte_span), "<P CLASS=\"Up\">one");
        assert_eq!(ps[0].classes, vec!["Up"]);
        assert_eq!(map.select_all("li").len(), 2);
        assert_eq!(map.select_all("ul > li").len(), 2);
        for tag in ["img", "br", "input"] {
            let e = map.find_by_selector(tag).unwrap();
            assert_eq!(e.byte_span, e.open_tag_span);
            assert_eq!(map.children(e.index).count(), 0);
        }
        assert_eq!(map.select_all("svg circle").len(), 1);
        assert_eq!(
            map.find_by_selector("svg > g > circle").unwrap().tag,
            "circle"
        );
        let textarea = map.find_by_selector("textarea").unwrap();
        assert_eq!(textarea.text_preview.as_deref(), Some("a <b> not a tag"));
        assert!(map.find_by_selector("b").is_none());
        let span = map.find_by_selector("section > span").unwrap();
        assert_eq!(span.byte_span.end, html.len());
        assert_eq!(span.text_preview.as_deref(), Some("open at eof"));
    }

    #[test]
    fn entities_decode_in_previews_but_spans_stay_raw() {
        let html = "<p>Web &amp; iPad &lt; 2&nbsp;сек &#x416;&#1046; &unknown; &copy;</p>";
        let map = SourceMap::parse(html);
        let p = map.find_by_selector("p").unwrap();
        assert_eq!(
            p.text_preview.as_deref(),
            Some("Web & iPad < 2\u{a0}сек ЖЖ &unknown; ©")
        );
        assert_eq!(slice(html, p.text_span.unwrap()), &html[3..html.len() - 4]);
        assert_eq!(decode_entities("a &amp;&amp; b"), "a && b");
        assert_eq!(decode_entities("no refs"), "no refs");
        assert_eq!(normalize_text("  a \n\t  b  ", true), "a b");
        assert_eq!(normalize_text("  a \n  b  ", false), "a \n  b");
    }

    #[test]
    fn mixed_content_uses_longest_direct_run() {
        let html = "<p>Hi <b>bold</b> and the longer tail</p>";
        let map = SourceMap::parse(html);
        let p = map.find_by_selector("p").unwrap();
        assert_eq!(p.text_preview.as_deref(), Some("and the longer tail"));
        assert_eq!(
            map.find_by_selector("p > b")
                .unwrap()
                .text_preview
                .as_deref(),
            Some("bold")
        );
    }

    #[test]
    fn find_by_byte_span_and_offset() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = map.find_by_selector("h1").unwrap();
        assert_eq!(map.find_by_byte_span(h1.byte_span).unwrap().index, h1.index);
        assert_eq!(
            map.find_by_byte_span(h1.text_span.unwrap()).unwrap().index,
            h1.index
        );
        assert_eq!(
            map.find_by_byte_span(h1.open_tag_span).unwrap().index,
            h1.index
        );
        let mid = h1.text_span.unwrap().start + 4;
        assert_eq!(
            map.find_by_byte_span(ByteSpan::new(mid, mid + 2))
                .unwrap()
                .index,
            h1.index
        );
        assert_eq!(map.element_at_offset(mid).unwrap().index, h1.index);
        let thumb = map.find_by_selector(".step-thumb").unwrap();
        assert_eq!(
            map.find_by_byte_span(thumb.style_attr_span.unwrap())
                .unwrap()
                .index,
            thumb.index
        );
    }

    #[test]
    fn find_best_match_scores_tag_classes_text_and_occurrence() {
        let map = SourceMap::parse(OVERVIEW);
        let classes = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let active = map
            .find_best_match("span", None, &classes(&["nav-btn", "active"]), None, None)
            .unwrap();
        assert_eq!(active.text_preview.as_deref(), Some("Note"));
        let lobby = map
            .find_best_match(
                "div",
                None,
                &classes(&["step-title"]),
                Some("  Point "),
                None,
            )
            .unwrap();
        assert_eq!(lobby.text_preview.as_deref(), Some("Point"));
        let by_occurrence = map
            .find_best_match("rect", None, &[], None, Some(2))
            .unwrap();
        assert_eq!(by_occurrence.index, map.select_all("rect")[2].index);
        assert!(
            map.find_best_match("table", None, &[], None, None)
                .is_none()
        );

        let html = "<div id=\"a\" class=\"x\">one</div><div id=\"b\" class=\"x\">two</div>";
        let map = SourceMap::parse(html);
        assert_eq!(
            map.find_best_match("DIV", Some("b"), &classes(&["x"]), None, Some(0))
                .unwrap()
                .id_attr
                .as_deref(),
            Some("b")
        );
    }

    #[test]
    fn find_best_match_maps_every_element_back_from_its_zero_based_occurrence() {
        for html in DECK {
            let map = SourceMap::parse(html);
            let mut seen: HashMap<&str, usize> = HashMap::new();
            for e in &map.elements {
                let occurrence = seen.entry(e.tag.as_str()).or_insert(0);
                let found = map
                    .find_best_match(
                        &e.tag,
                        e.id_attr.as_deref(),
                        &e.classes,
                        e.text_preview.as_deref(),
                        Some(*occurrence),
                    )
                    .unwrap();
                assert_eq!(found.index, e.index, "{}", e.selector);
                *occurrence += 1;
            }
        }
        // Identical classless, textless wrappers are told apart by position alone.
        let map = SourceMap::parse(OVERVIEW);
        let wrappers: Vec<_> = map
            .select_all(".step-card > div:nth-of-type(2)")
            .into_iter()
            .map(|e| e.index)
            .collect();
        let divs: Vec<_> = map.select_all("div").into_iter().map(|e| e.index).collect();
        for w in wrappers {
            let nth = divs.iter().position(|&d| d == w).unwrap();
            let found = map
                .find_best_match("div", None, &[], None, Some(nth))
                .unwrap();
            assert_eq!(found.index, w);
        }
    }

    #[test]
    fn line_of_offset_counts_newlines() {
        let html = "a\nб\nc";
        assert_eq!(SourceMap::line_of_offset(html, 0), 1);
        assert_eq!(SourceMap::line_of_offset(html, 2), 2);
        assert_eq!(SourceMap::line_of_offset(html, 5), 3);
        assert_eq!(SourceMap::line_of_offset(html, 999), 3);
    }

    #[test]
    fn duplicate_ids_and_escaped_classes_get_valid_selectors() {
        let html = "<body><div id=\"dup\" class=\"md:w-1/2\">a</div><div id=\"dup\" class=\"2col\">b</div><section><div class=\"x\">c</div></section><div class=\"x\">d</div></body>";
        let map = SourceMap::parse(html);
        for e in &map.elements {
            let all = map.select_all(&e.selector);
            assert_eq!(all.len(), 1, "{}", e.selector);
            assert_eq!(all[0].index, e.index);
        }
        assert_eq!(
            map.find_by_selector("div.md\\:w-1\\/2")
                .unwrap()
                .text_preview
                .as_deref(),
            Some("a")
        );
        assert_eq!(
            map.find_by_selector("div.\\32 col")
                .unwrap()
                .text_preview
                .as_deref(),
            Some("b")
        );
    }
}
