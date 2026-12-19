//! Surgical byte-range write-back for HTML artboards.
//!
//! Every mutator takes the current source text plus a [`SourceElement`] (or a
//! byte span) from [`SourceMap::parse`] and returns a new document that differs
//! from the input *only* inside the bytes the edit owns: the text run, the
//! `style` attribute value, or the element itself. Untouched declarations keep
//! their exact spelling, entities in unedited text stay encoded, and Cyrillic
//! text is copied verbatim, so a text tweak or a nudge is a one-line git diff.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use canvas_model::types::ByteSpan;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::source_map::{
    RAW_TEXT_ELEMENTS, SourceElement, SourceMap, VOID_ELEMENTS, char_ref_at, decode_entities,
    is_html_ws,
};

/// Errors raised by the byte-range mutators.
#[derive(Debug, thiserror::Error)]
pub enum PatchError {
    #[error("byte span {start}..{end} is out of bounds for a {len}-byte document")]
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
    #[error("byte offset {offset} is not on a UTF-8 character boundary")]
    NotCharBoundary { offset: usize },
    #[error("text span {start}..{end} contains markup and cannot be replaced as plain text")]
    SpanContainsMarkup { start: usize, end: usize },
    #[error("element no longer matches the document (re-parse the source map): {0}")]
    StaleElement(String),
    #[error("no element matches {0}")]
    ElementNotFound(String),
    #[error("element `{0}` has no editable text")]
    NoTextSpan(String),
    #[error("invalid CSS property name {0:?}")]
    InvalidProperty(String),
    #[error("invalid value {value:?} for `{property}`: {reason}")]
    InvalidValue {
        property: String,
        value: String,
        reason: String,
    },
    #[error("invalid patch: {0}")]
    InvalidPatch(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Outcome of a byte-range edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchResult {
    /// The full patched document.
    pub html: String,
    /// Byte range in the *input* that the edit replaced (for `patch_text`: the whole text span).
    pub old_span: ByteSpan,
    /// Byte range in `html` holding the replacement (for `patch_text`: the new text span).
    pub new_span: ByteSpan,
    /// False when the document is byte-identical to the input.
    pub changed: bool,
}

impl PatchResult {
    /// A no-op result pointing at `span`.
    pub fn unchanged(html: &str, span: ByteSpan) -> Self {
        Self {
            html: html.to_string(),
            old_span: span,
            new_span: span,
            changed: false,
        }
    }
}

/// Declarative element patch, as sent by agents (`artboard.patch`) and the UI.
///
/// The target is `selector` (preferred) or `byte_span`. Operations run in this
/// order, re-parsing the source map between each so spans stay exact:
/// `text`, `styles`, `resize`, `nudge`, `visible`. `delete: true` removes the
/// element and ignores every other operation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StylePatch {
    pub selector: Option<String>,
    pub byte_span: Option<ByteSpan>,
    /// New plain text for the element's primary text run.
    pub text: Option<String>,
    /// Inline style updates; `null` removes a property.
    pub styles: Option<BTreeMap<String, Option<String>>>,
    /// `[dx, dy]` in CSS px, accumulated into `transform: translate(...)`.
    pub nudge: Option<[f64; 2]>,
    /// `[width, height]` in CSS px; `null` leaves that axis alone.
    pub resize: Option<[Option<f64>; 2]>,
    pub visible: Option<bool>,
    pub delete: Option<bool>,
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

pub(crate) fn check_span(html: &str, span: ByteSpan) -> Result<(), PatchError> {
    if span.start > span.end || span.end > html.len() {
        return Err(PatchError::OutOfBounds {
            start: span.start,
            end: span.end,
            len: html.len(),
        });
    }
    for offset in [span.start, span.end] {
        if !html.is_char_boundary(offset) {
            return Err(PatchError::NotCharBoundary { offset });
        }
    }
    Ok(())
}

/// Replaces `old` (already validated) with `replacement`.
fn splice(html: &str, old: ByteSpan, replacement: &str) -> PatchResult {
    let mut out = String::with_capacity(html.len() - old.len() + replacement.len());
    out.push_str(&html[..old.start]);
    out.push_str(replacement);
    out.push_str(&html[old.end..]);
    PatchResult {
        changed: &html[old.start..old.end] != replacement,
        html: out,
        old_span: old,
        new_span: ByteSpan::new(old.start, old.start + replacement.len()),
    }
}

/// Checks that `elem` still describes the element at its recorded position in `html`.
fn validate_element(html: &str, elem: &SourceElement) -> Result<(), PatchError> {
    let stale = |why: &str| {
        Err(PatchError::StaleElement(format!(
            "{} ({why})",
            elem.selector
        )))
    };
    let b = html.as_bytes();
    let open = elem.open_tag_span;
    let whole = elem.byte_span;
    if open.start >= open.end
        || open.end > html.len()
        || whole.start != open.start
        || whole.end < open.end
        || whole.end > html.len()
    {
        return stale("spans out of range");
    }
    let name_end = open.start + 1 + elem.tag.len();
    if b[open.start] != b'<'
        || b[open.end - 1] != b'>'
        || name_end >= open.end
        || !b[open.start + 1..name_end].eq_ignore_ascii_case(elem.tag.as_bytes())
        || !(is_html_ws(b[name_end]) || matches!(b[name_end], b'/' | b'>'))
    {
        return stale("opening tag moved");
    }
    let pos = elem.open_tag_insert_pos;
    if pos <= open.start || pos >= open.end || !matches!(b[pos], b'>' | b'/') {
        return stale("insert position moved");
    }
    for span in [elem.style_attr_span, elem.style_attr_full_span]
        .into_iter()
        .flatten()
    {
        if span.start < open.start || span.end > open.end || span.start > span.end {
            return stale("style attribute moved");
        }
    }
    if let Some(text) = elem.text_span
        && (text.start < open.end || text.end > whole.end)
    {
        return stale("text moved");
    }
    Ok(())
}

/// Escapes plain text for an HTML text node: `&`, `<`, `>` and U+00A0 (as `&nbsp;`).
/// Everything else, Cyrillic and emoji included, is copied verbatim.
pub fn escape_text(s: &str) -> Cow<'_, str> {
    if !s.contains(['&', '<', '>', '\u{a0}']) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// SHA-256 lowercase hex digest of `content` (the artboard revision id; same
/// output as `document::content_revision`).
pub(crate) fn sha256_hex(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// One unit of raw text: a character, an entity, or a whitespace run.
struct TextToken {
    start: usize,
    end: usize,
    /// Decoded text when it differs from the raw bytes (entities).
    decoded: Option<Cow<'static, str>>,
    whitespace: bool,
    /// A `&` that is not a complete `&...;` reference; never keep it at the edge of an edit.
    open_ref: bool,
}

fn tokenize_text(raw: &str) -> Vec<TextToken> {
    let b = raw.as_bytes();
    let mut tokens = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < b.len() {
        if is_html_ws(b[i]) {
            let start = i;
            while i < b.len() && is_html_ws(b[i]) {
                i += 1;
            }
            tokens.push(TextToken {
                start,
                end: i,
                decoded: None,
                whitespace: true,
                open_ref: false,
            });
            continue;
        }
        if b[i] == b'&' {
            if let Some((decoded, len)) = char_ref_at(raw, i) {
                let open_ref = b[i + len - 1] != b';';
                tokens.push(TextToken {
                    start: i,
                    end: i + len,
                    decoded: Some(decoded),
                    whitespace: false,
                    open_ref,
                });
                i += len;
            } else {
                tokens.push(TextToken {
                    start: i,
                    end: i + 1,
                    decoded: None,
                    whitespace: false,
                    open_ref: true,
                });
                i += 1;
            }
            continue;
        }
        let len = raw[i..].chars().next().map_or(1, char::len_utf8);
        tokens.push(TextToken {
            start: i,
            end: i + len,
            decoded: None,
            whitespace: false,
            open_ref: false,
        });
        i += len;
    }
    tokens
}

/// How many bytes at the start (`front`) or end of `rest` the token accounts for.
fn token_match(token: &TextToken, raw: &str, rest: &str, front: bool) -> Option<usize> {
    let raw_text = &raw[token.start..token.end];
    let hit = |s: &str| {
        if front {
            rest.starts_with(s)
        } else {
            rest.ends_with(s)
        }
    };
    if token.whitespace {
        if hit(raw_text) {
            return Some(raw_text.len());
        }
        return hit(" ").then_some(1);
    }
    let decoded = token.decoded.as_deref().unwrap_or(raw_text);
    hit(decoded).then_some(decoded.len())
}

/// Finds the smallest raw byte range of `raw` to rewrite so it decodes to `new_text`.
/// Returns `(raw_start, raw_end, new_middle)`.
fn minimal_text_edit<'n>(raw: &str, new_text: &'n str) -> (usize, usize, &'n str) {
    let tokens = tokenize_text(raw);
    let (mut tp, mut np) = (0, 0);
    while tp < tokens.len() && !tokens[tp].open_ref {
        match token_match(&tokens[tp], raw, &new_text[np..], true) {
            Some(n) => {
                np += n;
                tp += 1;
            }
            None => break,
        }
    }
    let (mut ts, mut ns) = (tokens.len(), new_text.len());
    while ts > tp {
        match token_match(&tokens[ts - 1], raw, &new_text[np..ns], false) {
            Some(n) => {
                ns -= n;
                ts -= 1;
            }
            None => break,
        }
    }
    let raw_start = tokens.get(tp).map_or(raw.len(), |t| t.start);
    let raw_end = tokens.get(ts).map_or(raw.len(), |t| t.start);
    (raw_start, raw_end, &new_text[np..ns])
}

/// Replaces the plain text in `text_span` with `new_text`.
///
/// Only the bytes inside `text_span` change, and within it only the smallest
/// differing run: unchanged characters, entities (`&amp;`, `&nbsp;`) and line
/// breaks keep their exact source spelling. New text is escaped (`&`, `<`, `>`,
/// U+00A0); Cyrillic and emoji are written verbatim. `new_span` is the new text span.
pub fn patch_text(
    html: &str,
    text_span: ByteSpan,
    new_text: &str,
) -> Result<PatchResult, PatchError> {
    check_span(html, text_span)?;
    let raw = &html[text_span.start..text_span.end];
    if raw.contains('<') {
        return Err(PatchError::SpanContainsMarkup {
            start: text_span.start,
            end: text_span.end,
        });
    }
    let (raw_start, raw_end, middle) = minimal_text_edit(raw, new_text);
    let escaped = escape_text(middle);
    let edit = ByteSpan::new(text_span.start + raw_start, text_span.start + raw_end);
    let mut result = splice(html, edit, &escaped);
    result.old_span = text_span;
    result.new_span = ByteSpan::new(text_span.start, text_span.end - edit.len() + escaped.len());
    Ok(result)
}

// ---------------------------------------------------------------------------
// Inline style declarations
// ---------------------------------------------------------------------------

/// Result of scanning CSS declaration text from some offset.
struct CssScan {
    /// Index of the first top-level `;`, or the text length.
    stop: usize,
    /// First top-level `:` before `stop`.
    colon: Option<usize>,
    /// Text ended inside a string.
    open_quote: bool,
    /// Unclosed `(` / `[` depth at `stop`.
    depth: usize,
    /// A `)`/`]` appeared without an opener.
    unbalanced: bool,
}

/// Scans CSS respecting strings (literal or entity-encoded quotes), parentheses,
/// brackets, comments, escapes and HTML character references.
fn scan_css(raw: &str, from: usize) -> CssScan {
    let b = raw.as_bytes();
    let len = b.len();
    let mut scan = CssScan {
        stop: len,
        colon: None,
        open_quote: false,
        depth: 0,
        unbalanced: false,
    };
    let mut quote: Option<u8> = None;
    let mut j = from;
    while j < len {
        let c = b[j];
        if c == b'&'
            && let Some((decoded, ref_len)) = char_ref_at(raw, j)
        {
            if let Some(q @ (b'"' | b'\'')) = decoded
                .as_bytes()
                .first()
                .copied()
                .filter(|_| decoded.len() == 1)
            {
                quote = match quote {
                    None => Some(q),
                    Some(open) if open == q => None,
                    other => other,
                };
            }
            j += ref_len;
            continue;
        }
        if let Some(q) = quote {
            if c == b'\\' {
                j += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'\\' => {
                j += 2;
                continue;
            }
            b'(' | b'[' => scan.depth += 1,
            b')' | b']' => {
                if scan.depth == 0 {
                    scan.unbalanced = true;
                }
                scan.depth = scan.depth.saturating_sub(1);
            }
            b'/' if b.get(j + 1) == Some(&b'*') => {
                j = raw[j + 2..].find("*/").map_or(len, |p| j + 2 + p + 2);
                continue;
            }
            b':' if scan.depth == 0 && scan.colon.is_none() => scan.colon = Some(j),
            b';' if scan.depth == 0 => {
                scan.stop = j;
                return scan;
            }
            _ => {}
        }
        j += 1;
    }
    scan.open_quote = quote.is_some();
    scan
}

/// One declaration inside a `style` attribute value.
#[derive(Debug, Clone)]
struct Decl {
    /// Segment start (just after the previous `;`).
    start: usize,
    /// First non-whitespace byte of the declaration.
    text_start: usize,
    /// Normalized property name; empty when malformed (no `:`).
    name: String,
    /// Trimmed value range.
    value: (usize, usize),
    /// Segment end: after `;` when present, else end of the trimmed text.
    end: usize,
    has_semi: bool,
}

fn strip_css_comments(s: &str) -> Cow<'_, str> {
    if !s.contains("/*") {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find("/*") {
        out.push_str(&rest[..open]);
        rest = rest[open + 2..]
            .find("*/")
            .map_or("", |close| &rest[open + 2 + close + 2..]);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn normalize_property_name(name: &str) -> String {
    if name.starts_with("--") {
        name.to_string()
    } else {
        name.to_ascii_lowercase()
    }
}

/// Splits a raw `style` value into declarations plus the byte offset of the trailing remainder.
fn parse_declarations(raw: &str) -> (Vec<Decl>, usize) {
    let b = raw.as_bytes();
    let len = b.len();
    let mut decls = Vec::new();
    let mut seg = 0;
    while seg < len {
        let scan = scan_css(raw, seg);
        let stop = scan.stop.min(len);
        let has_semi = stop < len;
        let mut text_start = seg;
        while text_start < stop && is_html_ws(b[text_start]) {
            text_start += 1;
        }
        let mut text_end = stop;
        while text_end > text_start && is_html_ws(b[text_end - 1]) {
            text_end -= 1;
        }
        if text_start == text_end && !has_semi {
            break;
        }
        let (name, value) = match scan.colon {
            Some(colon) if colon >= text_start && colon < text_end => {
                let name = strip_css_comments(&raw[text_start..colon]);
                let mut value_start = colon + 1;
                while value_start < text_end && is_html_ws(b[value_start]) {
                    value_start += 1;
                }
                (
                    normalize_property_name(name.trim()),
                    (value_start, text_end),
                )
            }
            _ => (String::new(), (text_end, text_end)),
        };
        let end = if has_semi { stop + 1 } else { text_end };
        decls.push(Decl {
            start: seg,
            text_start,
            name,
            value,
            end,
            has_semi,
        });
        seg = end;
    }
    let tail = decls.last().map_or(0, |d| d.end);
    (decls, tail)
}

/// Validates and normalizes a property name (`color`, `-webkit-mask`, `--brand`).
fn validate_property(name: &str) -> Result<String, PatchError> {
    let n = name.trim();
    let ok = if let Some(custom) = n.strip_prefix("--") {
        !custom.is_empty()
            && custom
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
    } else {
        let core = n.strip_prefix('-').unwrap_or(n);
        core.starts_with(|c: char| c.is_ascii_alphabetic())
            && core.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    if ok {
        Ok(normalize_property_name(n))
    } else {
        Err(PatchError::InvalidProperty(name.to_string()))
    }
}

/// Validates a CSS value: no top-level `;`, balanced quotes and brackets.
fn validate_value(property: &str, value: &str) -> Result<(), PatchError> {
    let scan = scan_css(value, 0);
    let reason = if scan.stop < value.len() {
        "contains a top-level `;`"
    } else if scan.open_quote {
        "has an unterminated string"
    } else if scan.depth != 0 || scan.unbalanced {
        "has unbalanced brackets"
    } else if value.contains('\0') {
        "contains a NUL character"
    } else {
        return Ok(());
    };
    Err(PatchError::InvalidValue {
        property: property.to_string(),
        value: value.to_string(),
        reason: reason.to_string(),
    })
}

/// Encodes a CSS value for an attribute delimited by `quote`.
fn encode_attr_value(value: &str, quote: u8) -> String {
    let b = value.as_bytes();
    let mut s = String::with_capacity(value.len());
    for (i, c) in value.char_indices() {
        // Escape ampersands that would otherwise start a character reference.
        if c == '&'
            && b.get(i + 1)
                .is_some_and(|n| n.is_ascii_alphanumeric() || *n == b'#')
        {
            s.push_str("&amp;");
        } else {
            s.push(c);
        }
    }
    let (q, other, entity) = if quote == b'\'' {
        ('\'', '"', "&#39;")
    } else {
        ('"', '\'', "&quot;")
    };
    if !s.contains(q) {
        s
    } else if !s.contains(other) {
        // CSS strings accept either quote, so swap instead of entity-encoding.
        s.replace(q, &other.to_string())
    } else {
        s.replace(q, entity)
    }
}

/// Validated `(property, value)` operations, last write per property wins.
fn normalize_updates(
    updates: &[(&str, Option<&str>)],
) -> Result<Vec<(String, Option<String>)>, PatchError> {
    let mut ops: Vec<(String, Option<String>)> = Vec::with_capacity(updates.len());
    for (name, value) in updates {
        let name = validate_property(name)?;
        let value = match value.map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => {
                validate_value(&name, v)?;
                Some(v.to_string())
            }
            None => None,
        };
        match ops.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = value,
            None => ops.push((name, value)),
        }
    }
    Ok(ops)
}

/// Applies `ops` (values already attribute-encoded) to a raw `style` value,
/// preserving every untouched declaration byte-for-byte.
fn rewrite_style_value(raw: &str, ops: &[(String, Option<String>)]) -> String {
    let (decls, tail) = parse_declarations(raw);
    let mut value_edit: Vec<Option<&str>> = vec![None; decls.len()];
    let mut removed = vec![false; decls.len()];
    let mut appended: Vec<String> = Vec::new();
    for (name, value) in ops {
        let matching: Vec<usize> = (0..decls.len())
            .filter(|&k| !decls[k].name.is_empty() && decls[k].name == *name)
            .collect();
        match value {
            Some(v) => match matching.last() {
                Some(&k) => value_edit[k] = Some(v.as_str()),
                None => appended.push(format!("{name}: {v}")),
            },
            None => matching.iter().for_each(|&k| removed[k] = true),
        }
    }

    // Each kept declaration is preceded by the whitespace that originally followed
    // the previous kept one, so removals never glue or double separators and an
    // untouched value reproduces the input byte-for-byte.
    let lead_of = |k: usize| &raw[decls[k].start..decls[k].text_start];
    let mut out = String::with_capacity(raw.len() + 32);
    let mut prev_kept: Option<usize> = None;
    let mut last_has_semi = true;
    for (k, d) in decls.iter().enumerate() {
        if removed[k] {
            continue;
        }
        out.push_str(lead_of(prev_kept.map_or(0, |p| p + 1)));
        match value_edit[k] {
            Some(v) => {
                out.push_str(&raw[d.text_start..d.value.0]);
                out.push_str(v);
                out.push_str(&raw[d.value.1..d.end]);
            }
            None => out.push_str(&raw[d.text_start..d.end]),
        }
        prev_kept = Some(k);
        last_has_semi = d.has_semi;
    }
    let kept_any = prev_kept.is_some();
    if !appended.is_empty() {
        if kept_any {
            if !last_has_semi {
                out.push(';');
            }
            out.push(' ');
            out.push_str(&appended.join("; "));
            if last_has_semi {
                out.push(';');
            }
        } else {
            out.push_str(&appended.join("; "));
            out.push(';');
        }
    }
    out.push_str(&raw[tail..]);
    out
}

enum AttrValue {
    Quoted(u8),
    Unquoted,
    Missing,
}

fn attr_value_kind(html: &str, value: ByteSpan, full: ByteSpan) -> AttrValue {
    let b = html.as_bytes();
    if value.start > full.start && value.end < full.end {
        let q = b[value.start - 1];
        if matches!(q, b'"' | b'\'') && b[value.end] == q {
            return AttrValue::Quoted(q);
        }
    }
    if html[full.start..value.start].contains('=') {
        AttrValue::Unquoted
    } else {
        AttrValue::Missing
    }
}

/// Current inline value of `property` (entity-decoded), if the element's `style` sets it.
pub fn inline_style_value(html: &str, elem: &SourceElement, property: &str) -> Option<String> {
    let span = elem.style_attr_span?;
    let raw = html.get(span.start..span.end)?;
    let property = normalize_property_name(property.trim());
    let (decls, _) = parse_declarations(raw);
    decls
        .iter()
        .rev()
        .find(|d| d.name == property)
        .map(|d| decode_entities(&raw[d.value.0..d.value.1]).into_owned())
}

/// All inline declarations of the element as `(property, value)`, in source order.
pub fn inline_styles(html: &str, elem: &SourceElement) -> Vec<(String, String)> {
    let Some(raw) = elem.style_attr_span.and_then(|s| html.get(s.start..s.end)) else {
        return Vec::new();
    };
    parse_declarations(raw)
        .0
        .into_iter()
        .filter(|d| !d.name.is_empty())
        .map(|d| {
            (
                d.name,
                decode_entities(&raw[d.value.0..d.value.1]).into_owned(),
            )
        })
        .collect()
}

/// Sets (`Some`) or removes (`None`) inline CSS properties on `elem`.
///
/// Existing declarations are edited in place (only their value bytes change),
/// new ones are appended, removed ones disappear with their separator, and an
/// attribute left empty is removed entirely. When the element has no `style`,
/// ` style="..."` is inserted at `open_tag_insert_pos`. Values are parsed with
/// awareness of parentheses and quotes (`linear-gradient(...)`, `rgba(...)`,
/// `url("a;b")`). No byte outside the `style` attribute changes.
pub fn patch_inline_style(
    html: &str,
    elem: &SourceElement,
    updates: &[(&str, Option<&str>)],
) -> Result<PatchResult, PatchError> {
    validate_element(html, elem)?;
    let ops = normalize_updates(updates)?;
    let b = html.as_bytes();

    let Some(value_span) = elem.style_attr_span else {
        let decls: Vec<String> = ops
            .iter()
            .filter_map(|(n, v)| {
                v.as_ref()
                    .map(|v| format!("{n}: {}", encode_attr_value(v, b'"')))
            })
            .collect();
        let pos = elem.open_tag_insert_pos;
        if decls.is_empty() {
            return Ok(PatchResult::unchanged(html, ByteSpan::new(pos, pos)));
        }
        let body = format!("{};", decls.join("; "));
        let insert = if is_html_ws(b[pos - 1]) {
            let trailing = if b[pos] == b'/' { " " } else { "" };
            format!("style=\"{body}\"{trailing}")
        } else {
            format!(" style=\"{body}\"")
        };
        return Ok(splice(html, ByteSpan::new(pos, pos), &insert));
    };

    let full = elem.style_attr_full_span.unwrap_or(value_span);
    let kind = attr_value_kind(html, value_span, full);
    let quote = match kind {
        AttrValue::Quoted(q) => q,
        AttrValue::Unquoted | AttrValue::Missing => b'"',
    };
    let encoded: Vec<(String, Option<String>)> = ops
        .into_iter()
        .map(|(n, v)| (n, v.map(|v| encode_attr_value(&v, quote))))
        .collect();
    let raw = &html[value_span.start..value_span.end];
    let new_raw = rewrite_style_value(raw, &encoded);
    if new_raw == raw {
        return Ok(PatchResult::unchanged(html, value_span));
    }
    if new_raw.bytes().all(is_html_ws) {
        // Nothing left: drop the whole attribute and the whitespace before it.
        let mut start = full.start;
        while start > elem.open_tag_span.start + 1 && is_html_ws(b[start - 1]) {
            start -= 1;
        }
        return Ok(splice(html, ByteSpan::new(start, full.end), ""));
    }
    Ok(match kind {
        AttrValue::Quoted(_) => splice(html, value_span, &new_raw),
        AttrValue::Unquoted => splice(html, value_span, &format!("\"{new_raw}\"")),
        AttrValue::Missing => splice(
            html,
            ByteSpan::new(full.end, full.end),
            &format!("=\"{new_raw}\""),
        ),
    })
}

// ---------------------------------------------------------------------------
// Geometry & visibility
// ---------------------------------------------------------------------------

fn round2(v: f64) -> f64 {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

fn fmt_num(v: f64) -> String {
    let v = round2(v);
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn fmt_translate(x: f64, y: f64) -> String {
    format!("translate({}px, {}px)", fmt_num(x), fmt_num(y))
}

fn check_finite(property: &str, values: &[f64]) -> Result<(), PatchError> {
    match values.iter().find(|v| !v.is_finite()) {
        Some(v) => Err(PatchError::InvalidValue {
            property: property.to_string(),
            value: v.to_string(),
            reason: "must be a finite number".to_string(),
        }),
        None => Ok(()),
    }
}

fn parse_px(arg: &str) -> Option<f64> {
    let arg = arg.trim();
    let lower = arg.to_ascii_lowercase();
    match lower.strip_suffix("px") {
        Some(num) => num.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        None => arg.parse::<f64>().ok().filter(|v| *v == 0.0),
    }
}

/// First `translate(X, Y)` whose arguments are px (or `0`): `(start, end, x, y)`.
fn find_px_translate(t: &str) -> Option<(usize, usize, f64, f64)> {
    let lower = t.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut from = 0;
    while let Some(rel) = lower[from..].find("translate(") {
        let start = from + rel;
        let open = start + "translate".len();
        let mut depth = 0usize;
        let mut close = None;
        for (k, &c) in lb.iter().enumerate().skip(open) {
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(k);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        let at_boundary =
            start == 0 || !(lb[start - 1].is_ascii_alphanumeric() || lb[start - 1] == b'-');
        if at_boundary {
            let args: Vec<&str> = t[open + 1..close].split(',').collect();
            let parsed = match args.as_slice() {
                [x] => parse_px(x).map(|x| (x, 0.0)),
                [x, y] => parse_px(x).zip(parse_px(y)),
                _ => None,
            };
            if let Some((x, y)) = parsed {
                return Some((start, close + 1, x, y));
            }
        }
        from = close + 1;
    }
    None
}

/// New inline `transform` after nudging by `(dx, dy)`; `None` removes the property.
fn accumulate_translate(current: Option<&str>, dx: f64, dy: f64) -> Option<String> {
    let (dx, dy) = (round2(dx), round2(dy));
    if dx == 0.0 && dy == 0.0 {
        return current.map(str::to_string);
    }
    let Some(t) = current
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("none"))
    else {
        return Some(fmt_translate(dx, dy));
    };
    match find_px_translate(t) {
        Some((start, end, x, y)) => {
            let (nx, ny) = (round2(x + dx), round2(y + dy));
            if nx == 0.0 && ny == 0.0 {
                let before = t[..start].trim_end();
                let after = t[end..].trim_start();
                let joined = match (before.is_empty(), after.is_empty()) {
                    (false, false) => format!("{before} {after}"),
                    _ => format!("{before}{after}"),
                };
                (!joined.is_empty()).then_some(joined)
            } else {
                Some(format!(
                    "{}{}{}",
                    &t[..start],
                    fmt_translate(nx, ny),
                    &t[end..]
                ))
            }
        }
        // Non-px translates (e.g. `translate(-50%, -50%)`) stay intact; prepend a px one.
        None => Some(format!("{} {t}", fmt_translate(dx, dy))),
    }
}

/// Moves `elem` by `(dx, dy)` CSS px by accumulating into the first px
/// `translate(Xpx, Ypx)` of its inline `transform` (other transform functions
/// are preserved). Nudging back to `(0, 0)` removes what the nudge added, so a
/// round trip restores the original bytes.
pub fn nudge_element(
    html: &str,
    elem: &SourceElement,
    dx: f64,
    dy: f64,
) -> Result<PatchResult, PatchError> {
    validate_element(html, elem)?;
    check_finite("transform", &[dx, dy])?;
    let current = inline_style_value(html, elem, "transform");
    let next = accumulate_translate(current.as_deref(), dx, dy);
    if next == current {
        return Ok(PatchResult::unchanged(html, elem.open_tag_span));
    }
    patch_inline_style(html, elem, &[("transform", next.as_deref())])
}

/// Sets inline `width` / `height` in CSS px; `None` leaves that axis untouched.
pub fn resize_element(
    html: &str,
    elem: &SourceElement,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<PatchResult, PatchError> {
    validate_element(html, elem)?;
    for (property, value) in [("width", width), ("height", height)] {
        if let Some(v) = value {
            check_finite(property, &[v])?;
            if v < 0.0 {
                return Err(PatchError::InvalidValue {
                    property: property.to_string(),
                    value: v.to_string(),
                    reason: "must not be negative".to_string(),
                });
            }
        }
    }
    let w = width.map(|v| format!("{}px", fmt_num(v)));
    let h = height.map(|v| format!("{}px", fmt_num(v)));
    let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
    if let Some(w) = &w {
        updates.push(("width", Some(w)));
    }
    if let Some(h) = &h {
        updates.push(("height", Some(h)));
    }
    if updates.is_empty() {
        return Ok(PatchResult::unchanged(html, elem.open_tag_span));
    }
    patch_inline_style(html, elem, &updates)
}

/// Hides (`visibility: hidden`, layout preserved) or shows the element.
///
/// Showing removes an inline `visibility: hidden|collapse` and an inline
/// `display: none`; it cannot override hiding that comes from a stylesheet.
pub fn set_element_visibility(
    html: &str,
    elem: &SourceElement,
    visible: bool,
) -> Result<PatchResult, PatchError> {
    validate_element(html, elem)?;
    if !visible {
        return patch_inline_style(html, elem, &[("visibility", Some("hidden"))]);
    }
    let mut updates: Vec<(&str, Option<&str>)> = Vec::new();
    let is = |p: &str, values: &[&str]| {
        inline_style_value(html, elem, p).is_some_and(|v| {
            let v = v
                .trim()
                .trim_end_matches("!important")
                .trim()
                .to_ascii_lowercase();
            values.contains(&v.as_str())
        })
    };
    if is("visibility", &["hidden", "collapse"]) {
        updates.push(("visibility", None));
    }
    if is("display", &["none"]) {
        updates.push(("display", None));
    }
    if updates.is_empty() {
        return Ok(PatchResult::unchanged(html, elem.open_tag_span));
    }
    patch_inline_style(html, elem, &updates)
}

/// Removes the element. When it sits alone on its line(s), the whole lines go
/// too, so the diff is a clean line deletion. `<html>`, `<head>` and `<body>` are refused.
pub fn delete_element(html: &str, elem: &SourceElement) -> Result<PatchResult, PatchError> {
    validate_element(html, elem)?;
    if matches!(elem.tag.as_str(), "html" | "head" | "body") {
        return Err(PatchError::InvalidPatch(format!(
            "refusing to delete <{}>",
            elem.tag
        )));
    }
    let span = elem.byte_span;
    let b = html.as_bytes();
    let line_start = html[..span.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = html[span.end..]
        .find('\n')
        .map_or(html.len(), |i| span.end + i);
    let blank = |s: &[u8]| s.iter().all(|&c| matches!(c, b' ' | b'\t' | b'\r'));
    let alone = blank(&b[line_start..span.start]) && blank(&b[span.end..line_end]);
    let remove = if !alone {
        span
    } else if line_end < html.len() {
        ByteSpan::new(line_start, line_end + 1)
    } else if line_start > 0 {
        ByteSpan::new(line_start - 1, line_end)
    } else {
        ByteSpan::new(line_start, line_end)
    };
    Ok(splice(html, remove, ""))
}

// ---------------------------------------------------------------------------
// Declarative patches
// ---------------------------------------------------------------------------

fn resolve_target(map: &SourceMap, patch: &StylePatch) -> Result<usize, PatchError> {
    if let Some(selector) = patch.selector.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Some(e) = map.find_by_selector(selector) {
            return Ok(e.index);
        }
        if patch.byte_span.is_none() {
            return Err(PatchError::ElementNotFound(selector.to_string()));
        }
    }
    match patch.byte_span {
        Some(span) => map.find_by_byte_span(span).map(|e| e.index).ok_or_else(|| {
            PatchError::ElementNotFound(format!("byte span {}..{}", span.start, span.end))
        }),
        None => Err(PatchError::InvalidPatch(
            "a patch needs a `selector` or a `byteSpan`".to_string(),
        )),
    }
}

/// The element's text span, or the (whitespace-only) inside of an element with no child elements.
fn text_target(html: &str, map: &SourceMap, idx: usize) -> Result<ByteSpan, PatchError> {
    let e = &map.elements[idx];
    if let Some(span) = e.text_span {
        return Ok(span);
    }
    let fillable = !VOID_ELEMENTS.contains(&e.tag.as_str())
        && !RAW_TEXT_ELEMENTS.contains(&e.tag.as_str())
        && map.children(idx).next().is_none()
        && e.byte_span.end > e.open_tag_span.end;
    if fillable {
        let inner = &html[e.open_tag_span.end..e.byte_span.end];
        if let Some(rel) = inner.rfind("</") {
            let close = e.open_tag_span.end + rel;
            let closes_self = html[close + 2..]
                .get(..e.tag.len())
                .is_some_and(|name| name.eq_ignore_ascii_case(&e.tag));
            let content = &html[e.open_tag_span.end..close];
            if closes_self && !content.contains('<') {
                return Ok(ByteSpan::new(e.open_tag_span.end, close));
            }
        }
    }
    Err(PatchError::NoTextSpan(e.selector.clone()))
}

/// Smallest single span covering every difference between `old` and `new`.
fn envelope(old: &str, new: String) -> PatchResult {
    let (ob, nb) = (old.as_bytes(), new.as_bytes());
    let max = ob.len().min(nb.len());
    let mut prefix = 0;
    while prefix < max && ob[prefix] == nb[prefix] {
        prefix += 1;
    }
    while !old.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let max_suffix = max - prefix;
    let mut suffix = 0;
    while suffix < max_suffix && ob[ob.len() - 1 - suffix] == nb[nb.len() - 1 - suffix] {
        suffix += 1;
    }
    while !old.is_char_boundary(ob.len() - suffix) || !new.is_char_boundary(nb.len() - suffix) {
        suffix -= 1;
    }
    PatchResult {
        old_span: ByteSpan::new(prefix, ob.len() - suffix),
        new_span: ByteSpan::new(prefix, nb.len() - suffix),
        changed: old != new,
        html: new,
    }
}

enum Op<'p> {
    Text(&'p str),
    Styles(Vec<(&'p str, Option<&'p str>)>),
    Resize(Option<f64>, Option<f64>),
    Nudge(f64, f64),
    Visible(bool),
}

/// Applies a declarative [`StylePatch`].
///
/// The source map is re-parsed after every operation, so chained edits (text +
/// styles + nudge) each see exact spans. A single effective operation returns
/// its own precise spans; several return the envelope of all changes.
pub fn apply_patch(html: &str, patch: &StylePatch) -> Result<PatchResult, PatchError> {
    let mut map = SourceMap::parse(html);
    let idx = resolve_target(&map, patch)?;
    let tag = map.elements[idx].tag.clone();
    if patch.delete == Some(true) {
        return delete_element(html, &map.elements[idx]);
    }

    let mut ops: Vec<Op<'_>> = Vec::new();
    if let Some(text) = &patch.text {
        ops.push(Op::Text(text));
    }
    if let Some(styles) = &patch.styles {
        ops.push(Op::Styles(
            styles
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_deref()))
                .collect(),
        ));
    }
    if let Some([w, h]) = patch.resize {
        ops.push(Op::Resize(w, h));
    }
    if let Some([dx, dy]) = patch.nudge {
        ops.push(Op::Nudge(dx, dy));
    }
    if let Some(visible) = patch.visible {
        ops.push(Op::Visible(visible));
    }

    let mut current = html.to_string();
    let mut changed_steps = 0;
    let mut last: Option<PatchResult> = None;
    for op in ops {
        let elem = map
            .elements
            .get(idx)
            .filter(|e| e.tag == tag)
            .ok_or_else(|| {
                PatchError::StaleElement(format!("element #{idx} <{tag}> vanished mid-patch"))
            })?;
        let result = match op {
            Op::Text(text) => patch_text(&current, text_target(&current, &map, idx)?, text)?,
            Op::Styles(updates) => patch_inline_style(&current, elem, &updates)?,
            Op::Resize(w, h) => resize_element(&current, elem, w, h)?,
            Op::Nudge(dx, dy) => nudge_element(&current, elem, dx, dy)?,
            Op::Visible(v) => set_element_visibility(&current, elem, v)?,
        };
        if result.changed {
            changed_steps += 1;
            current.clone_from(&result.html);
            map = SourceMap::parse(&current);
            last = Some(result);
        }
    }
    Ok(match (changed_steps, last) {
        (1, Some(result)) => result,
        (0, _) | (_, None) => PatchResult::unchanged(html, map.elements[idx].byte_span),
        _ => envelope(html, current),
    })
}

// ---------------------------------------------------------------------------
// Disk
// ---------------------------------------------------------------------------

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically replaces `path` with `content` (temp file in the same directory,
/// `fsync`, then `rename`) and returns the SHA-256 hex revision of `content`.
///
/// Symlinks are followed (the link target is replaced) and existing file
/// permissions are preserved. The temp file is a hidden `.<name>.<pid>.<n>.tmp`
/// sibling, so `.html` watchers never see a half-written file.
pub fn write_atomic(path: &Path, content: &str) -> Result<String, PatchError> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let file_name = target
        .file_name()
        .ok_or_else(|| PatchError::InvalidPatch(format!("not a file path: {}", path.display())))?
        .to_string_lossy()
        .into_owned();
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let tmp = dir.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)?;
        if let Ok(d) = fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        Ok(())
    };
    if let Err(err) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(sha256_hex(content))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const OVERVIEW: &str = include_str!("../../../examples/demo-deck/02-overview.html");
    const COVER: &str = include_str!("../../../examples/demo-deck/01-cover.html");

    fn elem<'m>(map: &'m SourceMap, selector: &str) -> &'m SourceElement {
        map.find_by_selector(selector)
            .unwrap_or_else(|| panic!("no element {selector}"))
    }

    /// Lines that differ between two documents with the same line count.
    fn changed_lines(a: &str, b: &str) -> Vec<(String, String)> {
        assert_eq!(a.lines().count(), b.lines().count(), "line count changed");
        a.lines()
            .zip(b.lines())
            .filter(|(x, y)| x != y)
            .map(|(x, y)| (x.to_string(), y.to_string()))
            .collect()
    }

    /// Asserts that `new` equals `old` outside `[old_span]` / `[new_span]`.
    fn assert_only_span_changed(old: &str, r: &PatchResult) {
        assert_eq!(&old[..r.old_span.start], &r.html[..r.new_span.start]);
        assert_eq!(&old[r.old_span.end..], &r.html[r.new_span.end..]);
    }

    #[test]
    fn cyrillic_text_patch_is_a_one_line_diff() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1.h2");
        let span = h1.text_span.unwrap();
        let r = patch_text(
            OVERVIEW,
            span,
            "Napkin Canvas — одна доска для вас и ваших агентов",
        )
        .unwrap();
        assert!(r.changed);
        assert_only_span_changed(OVERVIEW, &r);
        assert_eq!(r.old_span, span);
        assert_eq!(
            &r.html[r.new_span.start..r.new_span.end],
            "Napkin Canvas — одна доска для вас и ваших агентов"
        );
        let diff = changed_lines(OVERVIEW, &r.html);
        assert_eq!(diff.len(), 1);
        assert_eq!(
            diff[0].1.trim(),
            "<h1 class=\"h2\">Napkin Canvas — одна доска для вас и ваших агентов</h1>"
        );

        // Re-parse: the new text is found at the new span, everything else is identical.
        let map2 = SourceMap::parse(&r.html);
        let h1b = elem(&map2, "h1.h2");
        assert_eq!(h1b.text_span, Some(r.new_span));
        assert_eq!(map2.len(), map.len());

        // Round trip back restores the original bytes exactly.
        let back = patch_text(
            &r.html,
            r.new_span,
            "Napkin Canvas — one board for you and your agents",
        )
        .unwrap();
        assert_eq!(back.html, OVERVIEW);
    }

    #[test]
    fn text_is_escaped_and_entities_are_preserved() {
        let html = "<p>x</p>";
        let r = patch_text(html, ByteSpan::new(3, 4), "a < b & c > d\u{a0}е").unwrap();
        assert_eq!(r.html, "<p>a &lt; b &amp; c &gt; d&nbsp;е</p>");

        // Existing entities outside the edited run keep their spelling.
        let map = SourceMap::parse(COVER);
        let tag = elem(&map, ".hero-tag:last-child");
        assert_eq!(tag.text_preview.as_deref(), Some("Mac & iPad"));
        let r = patch_text(COVER, tag.text_span.unwrap(), "Mac & iPhone").unwrap();
        let diff = changed_lines(COVER, &r.html);
        assert_eq!(diff.len(), 1);
        assert!(
            diff[0].1.contains("Mac &amp; iPhone</span>"),
            "{}",
            diff[0].1
        );
        assert_eq!(r.html.len(), COVER.len() + 2);

        let metric = map
            .select_all(".metric-val")
            .into_iter()
            .find(|e| e.text_preview.as_deref() == Some("< 20 ms"))
            .unwrap();
        assert_eq!(metric.text_preview.as_deref(), Some("< 20 ms"));
        let r = patch_text(COVER, metric.text_span.unwrap(), "< 10 ms").unwrap();
        assert!(changed_lines(COVER, &r.html)[0].1.contains("&lt; 10 ms"));
    }

    #[test]
    fn multiline_text_keeps_untouched_line_breaks() {
        let html = "<p>\n  Первая строка\n  вторая строка\n</p>";
        let map = SourceMap::parse(html);
        let p = elem(&map, "p");
        assert_eq!(
            p.text_preview.as_deref(),
            Some("Первая строка вторая строка")
        );
        let r = patch_text(html, p.text_span.unwrap(), "Первая строка вторая СТРОКА").unwrap();
        assert_eq!(r.html, "<p>\n  Первая строка\n  вторая СТРОКА\n</p>");
    }

    #[test]
    fn ambiguous_ampersands_never_merge_into_entities() {
        let html = "<p>R&D</p>";
        let r = patch_text(html, ByteSpan::new(3, 6), "R&lt;").unwrap();
        let map = SourceMap::parse(&r.html);
        assert_eq!(elem(&map, "p").text_preview.as_deref(), Some("R&lt;"));
    }

    #[test]
    fn text_patch_rejects_bad_spans() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1");
        let span = h1.text_span.unwrap();
        // "Napkin Canvas — o": byte 15 sits inside the 3-byte em dash.
        assert!(matches!(
            patch_text(OVERVIEW, ByteSpan::new(span.start + 15, span.end), "x"),
            Err(PatchError::NotCharBoundary { .. })
        ));
        assert!(matches!(
            patch_text(OVERVIEW, ByteSpan::new(0, OVERVIEW.len() + 1), "x"),
            Err(PatchError::OutOfBounds { .. })
        ));
        assert!(matches!(
            patch_text(OVERVIEW, h1.byte_span, "x"),
            Err(PatchError::SpanContainsMarkup { .. })
        ));
    }

    #[test]
    fn style_update_append_and_remove_with_gradients() {
        let map = SourceMap::parse(OVERVIEW);
        let thumb = elem(&map, ".step-card:nth-of-type(2) .step-thumb");
        let original_line = "<div class=\"step-thumb\" style=\"background: linear-gradient(135deg, #93c5fd, #1d4ed8);\"></div>";

        let r = patch_inline_style(OVERVIEW, thumb, &[("opacity", Some("0.5"))]).unwrap();
        assert_only_span_changed(OVERVIEW, &r);
        let diff = changed_lines(OVERVIEW, &r.html);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].0.trim(), original_line);
        assert_eq!(
            diff[0].1.trim(),
            "<div class=\"step-thumb\" style=\"background: linear-gradient(135deg, #93c5fd, #1d4ed8); opacity: 0.5;\"></div>"
        );

        let r = patch_inline_style(
            OVERVIEW,
            thumb,
            &[("BACKGROUND", Some("rgba(0, 0, 0, 0.5)"))],
        )
        .unwrap();
        assert_eq!(
            changed_lines(OVERVIEW, &r.html)[0].1.trim(),
            "<div class=\"step-thumb\" style=\"background: rgba(0, 0, 0, 0.5);\"></div>"
        );

        let r = patch_inline_style(OVERVIEW, thumb, &[("background", None)]).unwrap();
        assert_eq!(
            changed_lines(OVERVIEW, &r.html)[0].1.trim(),
            "<div class=\"step-thumb\"></div>"
        );
        let map2 = SourceMap::parse(&r.html);
        assert_eq!(
            elem(&map2, ".step-card:nth-of-type(2) .step-thumb").style_attr_span,
            None
        );

        let same = patch_inline_style(OVERVIEW, thumb, &[("color", None)]).unwrap();
        assert!(!same.changed);
        assert_eq!(same.html, OVERVIEW);
    }

    #[test]
    fn style_insert_when_absent_including_self_closing_svg() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1");
        let r = patch_inline_style(
            OVERVIEW,
            h1,
            &[("color", Some("#ff0000")), ("font-size", Some("64px"))],
        )
        .unwrap();
        assert_eq!(
            changed_lines(OVERVIEW, &r.html)[0].1.trim(),
            "<h1 class=\"h2\" style=\"color: #ff0000; font-size: 64px;\">Napkin Canvas — one board for you and your agents</h1>"
        );
        let rect = elem(&map, "svg > rect:nth-of-type(2)");
        let r = patch_inline_style(OVERVIEW, rect, &[("opacity", Some("0.5"))]).unwrap();
        assert_eq!(
            changed_lines(OVERVIEW, &r.html)[0].1.trim(),
            "<rect x=\"40\" y=\"70\" width=\"256\" height=\"144\" rx=\"10\" fill=\"#334155\" style=\"opacity: 0.5;\"/>"
        );
        let html = "<p>a<br />b</p>";
        let map = SourceMap::parse(html);
        let r = patch_inline_style(html, elem(&map, "br"), &[("display", Some("none"))]).unwrap();
        assert_eq!(r.html, "<p>a<br style=\"display: none;\" />b</p>");
        let back = patch_inline_style(
            &r.html,
            elem(&SourceMap::parse(&r.html), "br"),
            &[("display", None)],
        )
        .unwrap();
        assert_eq!(back.html, html);
    }

    #[test]
    fn style_parser_respects_quotes_comments_and_entities() {
        let html = r#"<div style="background: url(&quot;a;b.png&quot;) no-repeat; /* c;d */ color: red;font-family: 'A;B', serif">x</div>"#;
        let map = SourceMap::parse(html);
        let div = elem(&map, "div");
        assert_eq!(
            inline_style_value(html, div, "background").as_deref(),
            Some("url(\"a;b.png\") no-repeat")
        );
        assert_eq!(
            inline_style_value(html, div, "color").as_deref(),
            Some("red")
        );
        assert_eq!(
            inline_style_value(html, div, "font-family").as_deref(),
            Some("'A;B', serif")
        );
        let r = patch_inline_style(
            html,
            div,
            &[
                ("color", Some("blue")),
                ("font-family", Some("\"Inter\", sans-serif")),
            ],
        )
        .unwrap();
        assert_eq!(
            r.html,
            r#"<div style="background: url(&quot;a;b.png&quot;) no-repeat; /* c;d */ color: blue;font-family: 'Inter', sans-serif">x</div>"#
        );
        let r = patch_inline_style(html, div, &[("color", None)]).unwrap();
        assert_eq!(
            r.html,
            r#"<div style="background: url(&quot;a;b.png&quot;) no-repeat; font-family: 'A;B', serif">x</div>"#
        );
        let r =
            patch_inline_style(html, div, &[("background", None), ("opacity", Some("1"))]).unwrap();
        assert_eq!(
            r.html,
            r#"<div style="/* c;d */ color: red;font-family: 'A;B', serif; opacity: 1">x</div>"#
        );
        assert_eq!(inline_styles(html, div).len(), 3);
    }

    #[test]
    fn style_handles_single_quotes_unquoted_and_valueless_attributes() {
        let html = "<a style='color: red'>x</a><b style=color:red>y</b><i style>z</i>";
        let map = SourceMap::parse(html);
        let r =
            patch_inline_style(html, elem(&map, "a"), &[("font-family", Some("'Inter'"))]).unwrap();
        assert!(
            r.html
                .starts_with("<a style='color: red; font-family: \"Inter\"'>"),
            "{}",
            r.html
        );
        let r = patch_inline_style(html, elem(&map, "b"), &[("opacity", Some("1"))]).unwrap();
        assert!(
            r.html.contains("<b style=\"color:red; opacity: 1\">y</b>"),
            "{}",
            r.html
        );
        let r = patch_inline_style(html, elem(&map, "i"), &[("opacity", Some("1"))]).unwrap();
        assert!(
            r.html.contains("<i style=\"opacity: 1;\">z</i>"),
            "{}",
            r.html
        );
    }

    #[test]
    fn invalid_properties_and_values_are_rejected() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1");
        assert!(matches!(
            patch_inline_style(OVERVIEW, h1, &[("col or", Some("red"))]),
            Err(PatchError::InvalidProperty(_))
        ));
        assert!(matches!(
            patch_inline_style(OVERVIEW, h1, &[("color", Some("red; x: y"))]),
            Err(PatchError::InvalidValue { .. })
        ));
        assert!(matches!(
            patch_inline_style(OVERVIEW, h1, &[("content", Some("\"open"))]),
            Err(PatchError::InvalidValue { .. })
        ));
        assert!(matches!(
            patch_inline_style(OVERVIEW, h1, &[("width", Some("calc(1px"))]),
            Err(PatchError::InvalidValue { .. })
        ));
        assert!(
            patch_inline_style(
                OVERVIEW,
                h1,
                &[
                    ("--brand-color", Some("#fff")),
                    ("-webkit-line-clamp", Some("2"))
                ]
            )
            .is_ok()
        );
    }

    #[test]
    fn stale_elements_are_rejected() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1").clone();
        let shifted = format!(" {OVERVIEW}");
        assert!(matches!(
            patch_inline_style(&shifted, &h1, &[("color", Some("red"))]),
            Err(PatchError::StaleElement(_))
        ));
        assert!(matches!(
            delete_element("<p>tiny</p>", &h1),
            Err(PatchError::StaleElement(_))
        ));
    }

    #[test]
    fn nudge_accumulates_and_round_trips() {
        let map = SourceMap::parse(OVERVIEW);
        let h1 = elem(&map, "h1");
        let r1 = nudge_element(OVERVIEW, h1, 10.0, 5.0).unwrap();
        assert!(
            changed_lines(OVERVIEW, &r1.html)[0]
                .1
                .contains("style=\"transform: translate(10px, 5px);\"")
        );
        let m1 = SourceMap::parse(&r1.html);
        let r2 = nudge_element(&r1.html, elem(&m1, "h1"), 5.5, -10.0).unwrap();
        assert!(
            r2.html
                .contains("style=\"transform: translate(15.5px, -5px);\"")
        );
        let m2 = SourceMap::parse(&r2.html);
        let back = nudge_element(&r2.html, elem(&m2, "h1"), -15.5, 5.0).unwrap();
        assert_eq!(
            back.html, OVERVIEW,
            "nudging back to zero restores original bytes"
        );

        let thumb = elem(&map, ".step-thumb");
        let r = nudge_element(OVERVIEW, thumb, 0.1 + 0.2, 0.0).unwrap();
        assert!(r.html.contains(
            "linear-gradient(135deg, #cbd5e1, #64748b); transform: translate(0.3px, 0px);\""
        ));
        let back = nudge_element(
            &r.html,
            elem(&SourceMap::parse(&r.html), ".step-thumb"),
            -0.3,
            0.0,
        )
        .unwrap();
        assert_eq!(back.html, OVERVIEW);

        assert!(!nudge_element(OVERVIEW, h1, 0.0, 0.0).unwrap().changed);
        assert!(matches!(
            nudge_element(OVERVIEW, h1, f64::NAN, 0.0),
            Err(PatchError::InvalidValue { .. })
        ));
    }

    #[test]
    fn nudge_preserves_other_transform_functions() {
        let html = "<div style=\"transform: translate(-50%, -50%) rotate(3deg)\">x</div>";
        let map = SourceMap::parse(html);
        let r = nudge_element(html, elem(&map, "div"), 10.0, 0.0).unwrap();
        assert_eq!(
            r.html,
            "<div style=\"transform: translate(10px, 0px) translate(-50%, -50%) rotate(3deg)\">x</div>"
        );
        let r = nudge_element(&r.html, elem(&SourceMap::parse(&r.html), "div"), 2.0, 3.0).unwrap();
        assert_eq!(
            r.html,
            "<div style=\"transform: translate(12px, 3px) translate(-50%, -50%) rotate(3deg)\">x</div>"
        );
        let r = nudge_element(
            &r.html,
            elem(&SourceMap::parse(&r.html), "div"),
            -12.0,
            -3.0,
        )
        .unwrap();
        assert_eq!(r.html, html);
        assert_eq!(
            accumulate_translate(Some("none"), 1.0, 2.0).as_deref(),
            Some("translate(1px, 2px)")
        );
        assert_eq!(
            accumulate_translate(Some("translateX(4px)"), 1.0, 2.0).as_deref(),
            Some("translate(1px, 2px) translateX(4px)")
        );
        assert_eq!(
            accumulate_translate(Some("translate(4px)"), 1.0, 2.0).as_deref(),
            Some("translate(5px, 2px)")
        );
    }

    #[test]
    fn resize_and_visibility() {
        let map = SourceMap::parse(OVERVIEW);
        let thumb = elem(&map, ".step-thumb");
        let r = resize_element(OVERVIEW, thumb, Some(120.0), None).unwrap();
        assert!(r.html.contains("#64748b); width: 120px;\""));
        let r2 = resize_element(
            &r.html,
            elem(&SourceMap::parse(&r.html), ".step-thumb"),
            Some(64.25),
            Some(48.0),
        )
        .unwrap();
        assert!(
            r2.html
                .contains("#64748b); width: 64.25px; height: 48px;\"")
        );
        assert!(!resize_element(OVERVIEW, thumb, None, None).unwrap().changed);
        assert!(matches!(
            resize_element(OVERVIEW, thumb, Some(-1.0), None),
            Err(PatchError::InvalidValue { .. })
        ));

        let h1 = elem(&map, "h1");
        let hidden = set_element_visibility(OVERVIEW, h1, false).unwrap();
        assert!(
            hidden
                .html
                .contains("<h1 class=\"h2\" style=\"visibility: hidden;\">")
        );
        let shown = set_element_visibility(
            &hidden.html,
            elem(&SourceMap::parse(&hidden.html), "h1"),
            true,
        )
        .unwrap();
        assert_eq!(shown.html, OVERVIEW);
        assert!(!set_element_visibility(OVERVIEW, h1, true).unwrap().changed);
        let html = "<p style=\"display: none; color: red\">x</p>";
        let r = set_element_visibility(html, elem(&SourceMap::parse(html), "p"), true).unwrap();
        assert_eq!(r.html, "<p style=\"color: red\">x</p>");
    }

    #[test]
    fn delete_removes_whole_line_or_inline_span() {
        let map = SourceMap::parse(OVERVIEW);
        let title = elem(&map, ".step-card:nth-of-type(3) .step-title");
        let r = delete_element(OVERVIEW, title).unwrap();
        assert_eq!(r.html.lines().count(), OVERVIEW.lines().count() - 1);
        assert!(!r.html.contains("<div class=\"step-title\">Point</div>"));
        let removed = &OVERVIEW[r.old_span.start..r.old_span.end];
        assert_eq!(removed.trim(), "<div class=\"step-title\">Point</div>");
        assert!(removed.ends_with('\n'));
        let map2 = SourceMap::parse(&r.html);
        assert_eq!(map2.len(), map.len() - 1);

        let html = "<p>a <b>x</b> c</p>";
        let r = delete_element(html, elem(&SourceMap::parse(html), "b")).unwrap();
        assert_eq!(r.html, "<p>a  c</p>");
        assert!(matches!(
            delete_element(OVERVIEW, elem(&map, "body")),
            Err(PatchError::InvalidPatch(_))
        ));
    }

    #[test]
    fn apply_patch_chains_text_styles_and_nudge() {
        let json = r##"{
            "selector": "div.step-card:nth-of-type(2) > div > div.step-title",
            "text": "Смотри «Look»",
            "styles": { "color": "#1d4ed8", "font-weight": null },
            "nudge": [4, -2]
        }"##;
        let patch: StylePatch = serde_json::from_str(json).unwrap();
        let r = apply_patch(OVERVIEW, &patch).unwrap();
        assert!(r.changed);
        assert_only_span_changed(OVERVIEW, &r);
        let diff = changed_lines(OVERVIEW, &r.html);
        assert_eq!(diff.len(), 1);
        assert_eq!(
            diff[0].1.trim(),
            "<div class=\"step-title\" style=\"color: #1d4ed8; transform: translate(4px, -2px);\">Смотри «Look»</div>"
        );

        // Byte-span targeting + single op returns the precise text span.
        let map = SourceMap::parse(OVERVIEW);
        let desc = elem(&map, ".step-card:nth-of-type(4) .step-desc");
        let patch = StylePatch {
            byte_span: Some(desc.text_span.unwrap()),
            text: Some("Одна строка в диффе".into()),
            ..Default::default()
        };
        let r = apply_patch(OVERVIEW, &patch).unwrap();
        assert_eq!(r.old_span, desc.text_span.unwrap());
        assert_eq!(
            &r.html[r.new_span.start..r.new_span.end],
            "Одна строка в диффе"
        );

        // Filling an empty element.
        let html = "<div class=\"a\"></div>";
        let r = apply_patch(
            html,
            &StylePatch {
                selector: Some(".a".into()),
                text: Some("Новый".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.html, "<div class=\"a\">Новый</div>");

        let r = apply_patch(
            OVERVIEW,
            &StylePatch {
                selector: Some(".folio".into()),
                delete: Some(true),
                text: Some("ignored".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!r.html.contains("02 / HOW IT WORKS"));

        assert!(matches!(
            apply_patch(
                OVERVIEW,
                &StylePatch {
                    selector: Some(".nope".into()),
                    ..Default::default()
                }
            ),
            Err(PatchError::ElementNotFound(_))
        ));
        assert!(matches!(
            apply_patch(OVERVIEW, &StylePatch::default()),
            Err(PatchError::InvalidPatch(_))
        ));
        assert!(matches!(
            apply_patch(
                OVERVIEW,
                &StylePatch {
                    selector: Some(".steps".into()),
                    text: Some("x".into()),
                    ..Default::default()
                }
            ),
            Err(PatchError::NoTextSpan(_))
        ));
        let noop = apply_patch(
            OVERVIEW,
            &StylePatch {
                selector: Some("h1".into()),
                text: Some("Napkin Canvas — one board for you and your agents".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!noop.changed);
    }

    #[test]
    fn patch_result_and_style_patch_serde_are_camel_case() {
        let r = PatchResult::unchanged("<p></p>", ByteSpan::new(1, 2));
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("oldSpan").is_some() && v.get("newSpan").is_some());
        let p: StylePatch = serde_json::from_str(
            r#"{"byteSpan":{"start":1,"end":2},"resize":[100,null],"visible":false}"#,
        )
        .unwrap();
        assert_eq!(p.byte_span, Some(ByteSpan::new(1, 2)));
        assert_eq!(p.resize, Some([Some(100.0), None]));
    }

    #[test]
    fn write_atomic_replaces_file_and_returns_sha256() {
        let dir = std::env::temp_dir().join(format!(
            "canvas-html-patch-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("slide.html");
        fs::write(&path, "old").unwrap();
        let rev = write_atomic(&path, "hello").unwrap();
        assert_eq!(
            rev,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
        let rev2 = write_atomic(&path, OVERVIEW).unwrap();
        assert_eq!(rev2, sha256_hex(OVERVIEW));
        assert_eq!(fs::read_to_string(&path).unwrap(), OVERVIEW);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn envelope_respects_char_boundaries() {
        // 'д' (D0 B4) and 'е' (D0 B5) share their first byte.
        let r = envelope("абвд", "абве".to_string());
        assert_eq!(r.old_span, ByteSpan::new(6, 8));
        assert_eq!(r.new_span, ByteSpan::new(6, 8));
        assert!(r.changed);
    }
}
