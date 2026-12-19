//! Repairs to the PDF Skia writes, made before the file is compacted.
//!
//! **Files past 2 GB.** Skia keeps the position of each object in a 32-bit signed integer, so
//! in a file that large the cross-reference table holds positions that have wrapped around
//! (`startxref 18446744071678172926`). A viewer rebuilds the table by reading the whole file,
//! but nothing here can find the objects, so no other repair and no compaction would run:
//! `--compression share`, which has Skia store every photo losslessly first, returned that
//! multi-gigabyte intermediate file as it was. [`restore_offsets`] puts the true positions back.
//!
//! **Patterns inside form XObjects.** Skia draws every layer (an element with `opacity`, a
//! mask, a filter, a blend mode) as a form XObject, and paints gradients and images in it with
//! patterns. A pattern's matrix is relative to the space of the content stream that uses it,
//! which for a form is the form's own space: Poppler, PDFium and Acrobat read it that way.
//! macOS Quartz (Preview, Quick Look, Safari, iOS) keeps placing the pattern relative to the
//! page instead, as if the form had not been entered, so a photo under a mask comes out
//! upside down at twice the size and a gradient under `opacity` is stretched and shifted.
//!
//! Checked on hand-written files, Quartz gets this wrong in two places: in a form drawn as a
//! transparency group, and in the cell of a tiling pattern too large to be cached as a tile
//! (Skia writes a gradient with transparency as such a cell, the size of the layer, holding a
//! soft mask and a gradient). Patterns in a soft mask's group, and in a small cell, it places
//! correctly.
//!
//! No pattern matrix suits both readings unless the two spaces are the same, so that is what
//! [`align_form_spaces`] arranges, the way Skia itself writes a page without layers: each
//! form that uses a pattern is rewritten to be drawn with the page's own coordinates (its
//! content wrapped in the transform it used to be drawn with, the `Do` that draws it preceded
//! by the inverse), each such cell is rewritten with no matrix of its own, and their patterns
//! are moved into that space. Nothing about the page changes for a viewer that already drew
//! it right.
//!
//! **Soft masks larger than the page.** Quartz clips a soft mask's `/BBox` against the page's
//! `/MediaBox` without transforming it first, so a mask written in Skia's 150 dpi layer space
//! loses everything past the page's width and height in points. `export` already shrinks such
//! a mask into the unit square and scales it back with `/Matrix`, but only when the mask
//! holds no pattern, because a pattern has to move with it. A gradient with transparency
//! inside a layer is exactly a mask holding a pattern; those are shrunk here, with their
//! patterns, by [`Aligner::shrink_masks`].
//!
//! **Text for glyphs the character map leaves out.** See [`crate::glyph_text`]; the gaps in
//! each font's `ToUnicode` table are filled by [`fill_tounicode_gaps`].

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};

use crate::export::{
    collect_smask_form_ids, finish_pdf, is_pdf_boundary, is_pdf_ws, locate_object_stream,
    parse_ascii_usize, parse_indirect_ref, skip_pdf_opaque, skip_pdf_ws, split_pdf,
};

/// A decoded content stream larger than this is left alone.
const MAX_CONTENT_BYTES: u64 = 64 * 1024 * 1024;
/// Forms nested deeper than this are left alone.
const MAX_DEPTH: usize = 32;

/// Rewrites the cross-reference table of a file large enough for Skia's 32-bit positions to
/// have wrapped. Returns `pdf` unchanged when it is smaller than that, or when an object is
/// not where a wrapped position says it can be.
pub(crate) fn restore_offsets(pdf: Vec<u8>) -> Vec<u8> {
    if pdf.len() <= i32::MAX as usize {
        return pdf;
    }
    match unwrapped_xref(&pdf, 1 << 32) {
        Some((xref_at, offsets, trailer)) => {
            let mut out = pdf;
            out.truncate(xref_at);
            finish_pdf(&mut out, &offsets, &trailer);
            out
        }
        None => pdf,
    }
}

/// Reads a cross-reference table whose positions are only right modulo `modulus`: where the
/// table starts, where each object starts, and the trailer.
fn unwrapped_xref(pdf: &[u8], modulus: usize) -> Option<(usize, Vec<Option<usize>>, Vec<u8>)> {
    // A position that fits in ten digits is all a cross-reference table can hold.
    if pdf.len() > 9_999_999_999 {
        return None;
    }
    // The one place a wrapped position `stored` can stand for where `found` holds.
    let unwrap = |stored: usize, found: &dyn Fn(usize) -> bool| {
        (stored % modulus..pdf.len())
            .step_by(modulus)
            .find(|&at| found(at))
    };

    let tail_from = pdf.len().saturating_sub(128);
    let keyword = tail_from
        + pdf[tail_from..]
            .windows(9)
            .rposition(|w| w == b"startxref")?;
    let (stored, _) = parse_ascii_usize(pdf, skip_pdf_ws(pdf, keyword + 9))?;
    let xref_at = unwrap(stored, &|at| pdf[at..].starts_with(b"xref"))?;

    let (first, after) = parse_ascii_usize(pdf, skip_pdf_ws(pdf, xref_at + 4))?;
    let (count, after) = parse_ascii_usize(pdf, skip_pdf_ws(pdf, after))?;
    if first != 0 || !(2..=crate::export::MAX_DEDUP_PDF_OBJECTS).contains(&count) {
        return None;
    }
    let mut pos = skip_pdf_ws(pdf, after);
    let mut offsets = vec![None; count];
    for (id, offset) in offsets.iter_mut().enumerate() {
        let (stored, after) = parse_ascii_usize(pdf, pos)?;
        let (_, after) = parse_ascii_usize(pdf, skip_pdf_ws(pdf, after))?;
        let flag = skip_pdf_ws(pdf, after);
        pos = skip_pdf_ws(pdf, flag + 1);
        match *pdf.get(flag)? {
            b'n' => {
                let header = format!("{id} 0 obj");
                let at = unwrap(stored, &|at| {
                    pdf[at..].starts_with(header.as_bytes()) && (at == 0 || is_pdf_ws(pdf[at - 1]))
                })?;
                *offset = Some(at);
            }
            b'f' => {}
            _ => return None,
        }
    }
    if !pdf[pos..].starts_with(b"trailer") || pos >= keyword {
        return None;
    }
    Some((xref_at, offsets, pdf[pos..keyword].to_vec()))
}

/// Applies the repairs to what is drawn and to the text. Returns `pdf` unchanged when there
/// is nothing to repair, or when the file is not laid out the way Skia writes it.
pub(crate) fn repair(pdf: Vec<u8>) -> Vec<u8> {
    let repaired = {
        let Some(mut doc) = Doc::parse(&pdf) else {
            return pdf;
        };
        let aligned = align_form_spaces(&mut doc);
        if aligned.is_none() {
            // Half a rewrite is worse than none: start again from the file as written.
            doc = match Doc::parse(&pdf) {
                Some(doc) => doc,
                None => return pdf,
            };
        }
        fill_tounicode_gaps(&mut doc);
        doc.write()
    };
    repaired.unwrap_or(pdf)
}

// ---------------------------------------------------------------------------------------------
// Affine maps, in PDF's `[a b c d e f]` form: x' = a·x + c·y + e, y' = b·x + d·y + f.
// ---------------------------------------------------------------------------------------------

type Affine = [f64; 6];
const IDENTITY: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `first`, then `then`.
fn mul(first: Affine, then: Affine) -> Affine {
    let (a, b) = (first, then);
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn invert(m: Affine) -> Option<Affine> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv = [
        m[3] / det,
        -m[1] / det,
        -m[2] / det,
        m[0] / det,
        (m[2] * m[5] - m[3] * m[4]) / det,
        (m[1] * m[4] - m[0] * m[5]) / det,
    ];
    inv.iter().all(|v| v.is_finite()).then_some(inv)
}

/// Whether `m` moves nothing by more than a rounding error (a ten-thousandth of a point
/// across a page).
fn is_identity(m: Affine) -> bool {
    m[..4]
        .iter()
        .zip(IDENTITY)
        .all(|(v, i)| (v - i).abs() < 1e-7)
        && m[4].abs() < 1e-4
        && m[5].abs() < 1e-4
}

/// Rounds a map so that two maps equal but for floating-point noise share a key.
fn quantize(m: Affine) -> [i64; 6] {
    m.map(|v| (v * 1e5).round() as i64)
}

fn num(v: f64) -> String {
    let s = format!("{v:.12}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

fn nums(values: &[f64]) -> String {
    values.iter().map(|&v| num(v)).collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------------------------
// Reading dictionaries
// ---------------------------------------------------------------------------------------------

/// The index just past the PDF object that starts at `i` (after any whitespace).
fn value_end(b: &[u8], i: usize) -> Option<usize> {
    let i = skip_pdf_ws(b, i);
    match *b.get(i)? {
        b'<' if b.get(i + 1) == Some(&b'<') => {
            let mut j = i + 2;
            loop {
                j = skip_pdf_ws(b, j);
                if b[j..].starts_with(b">>") {
                    return Some(j + 2);
                }
                if b.get(j) != Some(&b'/') {
                    return None;
                }
                j = skip_pdf_opaque(b, j)?;
                j = value_end(b, j)?;
            }
        }
        b'[' => {
            let mut j = i + 1;
            loop {
                j = skip_pdf_ws(b, j);
                if *b.get(j)? == b']' {
                    return Some(j + 1);
                }
                j = value_end(b, j)?;
            }
        }
        b'(' | b'<' | b'/' => skip_pdf_opaque(b, i),
        c if c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.') => {
            if let Some((_, end)) = parse_indirect_ref(b, i) {
                return Some(end);
            }
            let mut j = i + 1;
            while j < b.len() && !is_pdf_boundary(b[j]) {
                j += 1;
            }
            Some(j)
        }
        c if c.is_ascii_alphabetic() => {
            let mut j = i + 1;
            while j < b.len() && !is_pdf_boundary(b[j]) {
                j += 1;
            }
            Some(j)
        }
        _ => None,
    }
}

/// One entry of a dictionary: where its key starts, and where its value starts and ends.
struct Entry {
    key_start: usize,
    start: usize,
    end: usize,
}

/// The entry `key` (written without its slash) of the dictionary that opens at `at`.
fn entry(b: &[u8], at: usize, key: &[u8]) -> Option<Entry> {
    let at = skip_pdf_ws(b, at);
    if !b[at..].starts_with(b"<<") {
        return None;
    }
    let mut j = at + 2;
    loop {
        j = skip_pdf_ws(b, j);
        if b[j..].starts_with(b">>") || b.get(j) != Some(&b'/') {
            return None;
        }
        let key_start = j;
        let key_end = skip_pdf_opaque(b, j)?;
        let start = skip_pdf_ws(b, key_end);
        let end = value_end(b, start)?;
        if &b[key_start + 1..key_end] == key {
            return Some(Entry {
                key_start,
                start,
                end,
            });
        }
        j = end;
    }
}

/// Every `/Name <id> 0 R` entry of the dictionary that opens at `at`, keyed without the slash.
fn refs_in(b: &[u8], at: usize) -> Option<HashMap<Vec<u8>, usize>> {
    let at = skip_pdf_ws(b, at);
    if !b[at..].starts_with(b"<<") {
        return None;
    }
    let mut out = HashMap::new();
    let mut j = at + 2;
    loop {
        j = skip_pdf_ws(b, j);
        if b[j..].starts_with(b">>") {
            return Some(out);
        }
        if b.get(j) != Some(&b'/') {
            return None;
        }
        let key_end = skip_pdf_opaque(b, j)?;
        let start = skip_pdf_ws(b, key_end);
        let end = value_end(b, start)?;
        if let Some((id, _)) = parse_indirect_ref(b, start) {
            out.insert(b[j + 1..key_end].to_vec(), id);
        }
        j = end;
    }
}

fn name_is(b: &[u8], key: &[u8], value: &[u8]) -> bool {
    entry(b, 0, key).is_some_and(|e| &b[e.start..e.end] == value)
}

fn ref_at(b: &[u8], key: &[u8]) -> Option<usize> {
    let e = entry(b, 0, key)?;
    parse_indirect_ref(b, e.start).map(|(id, _)| id)
}

/// The numbers of an array value such as `[0 0 834 835]`.
fn number_array(value: &[u8]) -> Option<Vec<f64>> {
    let inner = value.strip_prefix(b"[")?.strip_suffix(b"]")?;
    std::str::from_utf8(inner)
        .ok()?
        .split_ascii_whitespace()
        .map(|t| t.parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect()
}

fn matrix_of(dict: &[u8]) -> Option<Affine> {
    match entry(dict, 0, b"Matrix") {
        Some(e) => number_array(&dict[e.start..e.end])?.try_into().ok(),
        None => Some(IDENTITY),
    }
}

/// A replacement of `start..end` by `text`.
struct Edit {
    start: usize,
    end: usize,
    text: Vec<u8>,
}

fn apply_edits(bytes: &[u8], mut edits: Vec<Edit>) -> Vec<u8> {
    edits.sort_by_key(|e| e.start);
    let mut out =
        Vec::with_capacity(bytes.len() + edits.iter().map(|e| e.text.len()).sum::<usize>());
    let mut at = 0;
    for edit in edits {
        if edit.start < at {
            continue; // overlapping edits cannot both apply; the first one stands
        }
        out.extend_from_slice(&bytes[at..edit.start]);
        out.extend_from_slice(&edit.text);
        at = edit.end;
    }
    out.extend_from_slice(&bytes[at..]);
    out
}

// ---------------------------------------------------------------------------------------------
// The document
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Obj<'a> {
    /// The dictionary (or other value) of the object, without `<id> 0 obj` and `endobj`.
    dict: Cow<'a, [u8]>,
    /// The stream's bytes as stored (still compressed, if they are).
    stream: Option<Cow<'a, [u8]>>,
    /// The object exactly as it was read; `None` once it has been changed.
    raw: Option<&'a [u8]>,
}

impl Obj<'_> {
    /// The decoded stream, when it is stored plain or deflated.
    fn content(&self) -> Option<Vec<u8>> {
        let stream = self.stream.as_deref()?;
        if entry(&self.dict, 0, b"DecodeParms").is_some() {
            return None;
        }
        match entry(&self.dict, 0, b"Filter") {
            None => Some(stream.to_vec()),
            Some(e) if &self.dict[e.start..e.end] == b"/FlateDecode" => {
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(stream)
                    .take(MAX_CONTENT_BYTES + 1)
                    .read_to_end(&mut out)
                    .ok()?;
                (out.len() as u64 <= MAX_CONTENT_BYTES).then_some(out)
            }
            Some(_) => None,
        }
    }

    /// The object with `dict` and a new stream holding `content`, stored the way the old one
    /// was (deflated or plain).
    fn with_content(&self, dict: Vec<u8>, content: &[u8]) -> Option<Obj<'static>> {
        let deflated = entry(&dict, 0, b"Filter").is_some();
        let payload = if deflated {
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(content).ok()?;
            enc.finish().ok()?
        } else {
            content.to_vec()
        };
        let length = entry(&dict, 0, b"Length")?;
        let dict = apply_edits(
            &dict,
            vec![Edit {
                start: length.start,
                end: length.end,
                text: payload.len().to_string().into_bytes(),
            }],
        );
        Some(Obj {
            dict: Cow::Owned(dict),
            stream: Some(Cow::Owned(payload)),
            raw: None,
        })
    }
}

struct Doc<'a> {
    header: &'a [u8],
    trailer: &'a [u8],
    /// Object numbers in the order they are written.
    order: Vec<usize>,
    objs: HashMap<usize, Obj<'a>>,
    /// The next unused object number.
    next_id: usize,
    changed: bool,
}

impl<'a> Doc<'a> {
    fn parse(pdf: &'a [u8]) -> Option<Self> {
        let parts = split_pdf(pdf)?;
        let mut objs = HashMap::with_capacity(parts.objects.len());
        let mut order = Vec::with_capacity(parts.objects.len());
        for &(id, raw) in &parts.objects {
            let (hdr_id, a) = parse_ascii_usize(raw, 0)?;
            let b = skip_pdf_ws(raw, a);
            let (hdr_gen, c) = parse_ascii_usize(raw, b)?;
            let d = skip_pdf_ws(raw, c);
            if hdr_id != id || hdr_gen != 0 || !raw[d..].starts_with(b"obj") {
                return None;
            }
            let body = d + 3;
            let (dict, stream) = match locate_object_stream(raw, body).ok()? {
                Some((dict, s, e)) => (dict, Some(Cow::Borrowed(&raw[s..e]))),
                None => {
                    let rest = raw[body..].trim_ascii();
                    (rest.strip_suffix(b"endobj")?.trim_ascii(), None)
                }
            };
            order.push(id);
            objs.insert(
                id,
                Obj {
                    dict: Cow::Borrowed(dict),
                    stream,
                    raw: Some(raw),
                },
            );
        }
        Some(Doc {
            header: parts.header,
            trailer: parts.trailer,
            order,
            objs,
            next_id: parts.count,
            changed: false,
        })
    }

    fn put(&mut self, id: usize, obj: Obj<'a>) {
        if self.objs.insert(id, obj).is_none() {
            self.order.push(id);
        }
        self.changed = true;
    }

    fn new_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id - 1
    }

    /// The file with every change in it, or `None` when nothing changed.
    fn write(&self) -> Option<Vec<u8>> {
        if !self.changed {
            return None;
        }
        let mut out = Vec::new();
        out.extend_from_slice(self.header);
        let mut offsets: Vec<Option<usize>> = vec![None; self.next_id];
        for &id in &self.order {
            let obj = &self.objs[&id];
            offsets[id] = Some(out.len());
            match obj.raw {
                Some(raw) => out.extend_from_slice(raw),
                None => {
                    let _ = writeln!(out, "{id} 0 obj");
                    out.extend_from_slice(&obj.dict);
                    out.push(b'\n');
                    if let Some(stream) = &obj.stream {
                        out.extend_from_slice(b"stream\n");
                        out.extend_from_slice(stream);
                        out.extend_from_slice(b"\nendstream\n");
                    }
                    out.extend_from_slice(b"endobj\n");
                }
            }
        }
        // The table grew when objects were added: `/Size` has to say so.
        let dict_at = self.trailer.windows(2).position(|w| w == b"<<")?;
        let size = entry(self.trailer, dict_at, b"Size")?;
        let trailer = apply_edits(
            self.trailer,
            vec![Edit {
                start: size.start,
                end: size.end,
                text: self.next_id.to_string().into_bytes(),
            }],
        );
        finish_pdf(&mut out, &offsets, &trailer);
        Some(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Patterns inside form XObjects
// ---------------------------------------------------------------------------------------------

/// What a content stream can name: the forms it draws, the patterns it paints with and the
/// graphics states it sets.
#[derive(Default)]
struct Resources {
    xobjects: HashMap<Vec<u8>, usize>,
    patterns: HashMap<Vec<u8>, usize>,
    gstates: HashMap<Vec<u8>, usize>,
}

/// The `/Resources` of `dict`. `None` when they are not written inline.
fn resources(dict: &[u8]) -> Option<Resources> {
    let Some(res) = entry(dict, 0, b"Resources") else {
        return Some(Resources::default());
    };
    let sub = |key: &[u8]| -> Option<HashMap<Vec<u8>, usize>> {
        match entry(dict, res.start, key) {
            Some(e) => refs_in(dict, e.start),
            None => Some(HashMap::new()),
        }
    };
    if !dict[res.start..].starts_with(b"<<") {
        return None;
    }
    Some(Resources {
        xobjects: sub(b"XObject")?,
        patterns: sub(b"Pattern")?,
        gstates: sub(b"ExtGState")?,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    XObject,
    Pattern,
}

/// A resource a rewritten stream now needs: its kind, its name and the object it names.
type Added = (Kind, String, usize);

/// The edits that add `added` to the inline `/Resources` of `dict`.
fn resource_edits(dict: &[u8], added: &[Added]) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    if added.is_empty() {
        return Some(edits);
    }
    let dict_at = skip_pdf_ws(dict, 0);
    if !dict[dict_at..].starts_with(b"<<") {
        return None;
    }
    let res = entry(dict, 0, b"Resources");
    if res
        .as_ref()
        .is_some_and(|r| !dict[r.start..].starts_with(b"<<"))
    {
        return None;
    }
    let mut fresh = Vec::new();
    for (kind, key) in [
        (Kind::XObject, &b"XObject"[..]),
        (Kind::Pattern, &b"Pattern"[..]),
    ] {
        let mut entries = Vec::new();
        for (_, name, id) in added.iter().filter(|(k, _, _)| *k == kind) {
            let _ = write!(entries, " /{name} {id} 0 R");
        }
        if entries.is_empty() {
            continue;
        }
        let existing = res.as_ref().and_then(|r| entry(dict, r.start, key));
        match existing {
            Some(sub) if dict[sub.start..].starts_with(b"<<") => edits.push(Edit {
                start: sub.start + 2,
                end: sub.start + 2,
                text: entries,
            }),
            Some(_) => return None,
            None => {
                let _ = write!(fresh, " /{} <<", String::from_utf8_lossy(key));
                fresh.extend_from_slice(&entries);
                fresh.extend_from_slice(b" >>");
            }
        }
    }
    if !fresh.is_empty() {
        match res {
            Some(res) => edits.push(Edit {
                start: res.start + 2,
                end: res.start + 2,
                text: fresh,
            }),
            None => {
                let mut text = b" /Resources <<".to_vec();
                text.extend_from_slice(&fresh);
                text.extend_from_slice(b" >>");
                edits.push(Edit {
                    start: dict_at + 2,
                    end: dict_at + 2,
                    text,
                });
            }
        }
    }
    Some(edits)
}

enum Token {
    Number(f64),
    Name,
    Operator,
    Other,
}

/// The next token of a content stream at or after `i`: its kind, start and end. `Ok(None)` at
/// the end, `Err` for anything this reader does not understand.
fn next_token(b: &[u8], mut i: usize) -> Result<Option<(Token, usize, usize)>, ()> {
    loop {
        i = skip_pdf_ws(b, i);
        match b.get(i) {
            None => return Ok(None),
            Some(b'%') => i = skip_pdf_opaque(b, i).ok_or(())?,
            Some(_) => break,
        }
    }
    let c = b[i];
    let word_end = |from: usize| {
        let mut j = from;
        while j < b.len() && !is_pdf_boundary(b[j]) {
            j += 1;
        }
        j
    };
    Ok(Some(match c {
        b'/' => (Token::Name, i, skip_pdf_opaque(b, i).ok_or(())?),
        b'(' => (Token::Other, i, skip_pdf_opaque(b, i).ok_or(())?),
        b'<' | b'[' => (Token::Other, i, value_end(b, i).ok_or(())?),
        c if c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.') => {
            let end = word_end(i + 1);
            match std::str::from_utf8(&b[i..end])
                .ok()
                .and_then(|t| t.parse::<f64>().ok())
            {
                Some(v) if v.is_finite() => (Token::Number(v), i, end),
                _ => return Err(()),
            }
        }
        c if c.is_ascii_alphabetic() || matches!(c, b'\'' | b'"') => {
            let mut end = i + 1;
            while end < b.len() && !is_pdf_boundary(b[end]) {
                end += 1;
            }
            (Token::Operator, i, end)
        }
        _ => return Err(()),
    }))
}

struct Aligner<'d, 'a> {
    doc: &'d mut Doc<'a>,
    /// Whether a form paints with a pattern, itself or through a form it draws.
    uses_patterns: HashMap<usize, bool>,
    /// Streams already rewritten where they stand.
    in_place: HashSet<usize>,
    /// Forms rewritten for a given placement: (form, placement) to the new form.
    placed: HashMap<(usize, [i64; 6]), usize>,
    /// Patterns to copy once every stream is rewritten: (new pattern, old pattern, the map
    /// from the old pattern's parent space to the new one's).
    pattern_copies: Vec<(usize, usize, Affine)>,
    moved_patterns: HashMap<(usize, [i64; 6]), usize>,
    /// The streams as first read: every rewrite starts from these, never from a rewrite.
    original: HashMap<usize, Obj<'a>>,
}

impl<'a> Aligner<'_, 'a> {
    fn is_form(&self, id: usize) -> bool {
        self.original
            .get(&id)
            .is_some_and(|o| o.stream.is_some() && name_is(&o.dict, b"Subtype", b"/Form"))
    }

    /// Whether `id` is the cell of a tiling pattern that itself paints with a pattern, sets
    /// a soft mask or draws a form that paints with one: a cell whose own space matters.
    fn is_composite_cell(&mut self, id: usize, depth: usize) -> bool {
        let Some(obj) = self.original.get(&id) else {
            return false;
        };
        if obj.stream.is_none() || !name_is(&obj.dict, b"PatternType", b"1") {
            return false;
        }
        let Some(res) = resources(&obj.dict) else {
            return false;
        };
        let masks = res.gstates.values().any(|g| {
            self.original
                .get(g)
                .and_then(|g| {
                    entry(&g.dict, 0, b"SMask").map(|e| g.dict[e.start..].starts_with(b"<<"))
                })
                .unwrap_or(false)
        });
        let forms: Vec<usize> = res.xobjects.values().copied().collect();
        !res.patterns.is_empty()
            || masks
            || forms
                .into_iter()
                .any(|form| self.is_form(form) && self.uses_patterns(form, depth + 1))
    }

    fn uses_patterns(&mut self, id: usize, depth: usize) -> bool {
        if let Some(&known) = self.uses_patterns.get(&id) {
            return known;
        }
        if depth > MAX_DEPTH {
            return false;
        }
        self.uses_patterns.insert(id, false); // a form that draws itself stops here
        let uses = match self.original.get(&id).and_then(|o| resources(&o.dict)) {
            Some(res) => {
                !res.patterns.is_empty() || {
                    let children: Vec<usize> = res.xobjects.values().copied().collect();
                    children
                        .into_iter()
                        .any(|child| self.is_form(child) && self.uses_patterns(child, depth + 1))
                }
            }
            None => false,
        };
        self.uses_patterns.insert(id, uses);
        uses
    }

    /// Rewrites `content`, a stream whose space maps to the space patterns are placed in (the
    /// page's, a soft mask's or a pattern cell's) by `to_base`. Returns the new content and
    /// the resources it now needs.
    fn rewrite(
        &mut self,
        content: &[u8],
        res: &Resources,
        to_base: Affine,
        depth: usize,
        forms: bool,
    ) -> Option<(Vec<u8>, Vec<Added>)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut edits: Vec<Edit> = Vec::new();
        let mut added: Vec<Added> = Vec::new();
        let mut ctm = IDENTITY;
        let mut saved: Vec<Affine> = Vec::new();
        let mut operands: Vec<f64> = Vec::new();
        let mut name: Option<(usize, usize)> = None;
        let mut at = 0;
        while let Some((token, start, end)) = next_token(content, at).ok()? {
            at = end;
            match token {
                Token::Number(v) => operands.push(v),
                Token::Name => name = Some((start, end)),
                Token::Other => {}
                Token::Operator => {
                    match &content[start..end] {
                        b"q" => saved.push(ctm),
                        b"Q" => ctm = saved.pop()?,
                        b"cm" => {
                            let m: Affine = operands
                                .get(operands.len().checked_sub(6)?..)?
                                .try_into()
                                .ok()?;
                            ctm = mul(m, ctm);
                        }
                        // Inline image data is binary; Skia never writes one.
                        b"BI" => return None,
                        b"Do" => {
                            let (ns, ne) = name?;
                            let child = res.xobjects.get(&content[ns + 1..ne]).copied();
                            if forms
                                && let Some(child) = child.filter(|&c| self.is_form(c))
                                && self.uses_patterns(child, depth)
                            {
                                let site = mul(ctm, to_base);
                                let own = matrix_of(&self.original[&child].dict)?;
                                let placement = mul(own, site);
                                if is_identity(placement) && is_identity(own) {
                                    self.rewrite_in_place(child, depth + 1)?;
                                } else if let Some(back) = invert(site) {
                                    let new = self.place_form(child, placement, depth + 1)?;
                                    let new_name = format!("NK{new}");
                                    let mut text = Vec::new();
                                    let _ = write!(text, "q {} cm /{new_name} Do Q", nums(&back));
                                    edits.push(Edit {
                                        start: ns,
                                        end,
                                        text,
                                    });
                                    added.push((Kind::XObject, new_name, new));
                                }
                            }
                        }
                        b"scn" | b"SCN" => {
                            if let Some((ns, ne)) = name
                                && let Some(&pattern) = res.patterns.get(&content[ns + 1..ne])
                                && let Some(own) = self
                                    .original
                                    .get(&pattern)
                                    .filter(|o| entry(&o.dict, 0, b"PatternType").is_some())
                                    .and_then(|o| matrix_of(&o.dict))
                            {
                                let placement = mul(own, to_base);
                                // A cell that paints with patterns of its own must have no
                                // matrix at all; anything else only has to be moved.
                                let new = if forms && self.is_composite_cell(pattern, depth) {
                                    if is_identity(placement) && is_identity(own) {
                                        None // a root: rewritten where it stands
                                    } else {
                                        Some(self.place_form(pattern, placement, depth + 1)?)
                                    }
                                } else if is_identity(to_base) {
                                    None
                                } else {
                                    Some(self.move_pattern(pattern, to_base))
                                };
                                if let Some(new) = new {
                                    let new_name = format!("NK{new}");
                                    edits.push(Edit {
                                        start: ns,
                                        end: ne,
                                        text: format!("/{new_name}").into_bytes(),
                                    });
                                    added.push((Kind::Pattern, new_name, new));
                                }
                            }
                        }
                        _ => {}
                    }
                    operands.clear();
                    name = None;
                }
            }
        }
        added.sort_by(|a, b| a.1.cmp(&b.1));
        added.dedup_by(|a, b| a.1 == b.1);
        Some((apply_edits(content, edits), added))
    }

    /// Rewrites stream `id` where it stands: its space already is the space patterns are
    /// placed in. `holder` is the object whose dictionary carries the resources (the page for
    /// a page's content, otherwise the stream itself).
    fn rewrite_stream(&mut self, id: usize, holder: usize, depth: usize) -> Option<()> {
        if !self.in_place.insert(id) {
            return Some(());
        }
        let obj = self.original.get(&id)?.clone();
        let holder_dict = self.original.get(&holder)?.dict.to_vec();
        let content = obj.content()?;
        let res = resources(&holder_dict)?;
        let (new_content, added) = self.rewrite(&content, &res, IDENTITY, depth, true)?;
        if new_content == content && added.is_empty() {
            return Some(());
        }
        let adds = resource_edits(&holder_dict, &added)?;
        let new_holder_dict = apply_edits(&holder_dict, adds);
        if holder == id {
            self.doc
                .put(id, obj.with_content(new_holder_dict, &new_content)?);
        } else {
            self.doc
                .put(id, obj.with_content(obj.dict.to_vec(), &new_content)?);
            let mut page = self.doc.objs.get(&holder)?.clone();
            page.dict = Cow::Owned(new_holder_dict);
            page.raw = None;
            self.doc.put(holder, page);
        }
        Some(())
    }

    fn rewrite_in_place(&mut self, id: usize, depth: usize) -> Option<()> {
        self.rewrite_stream(id, id, depth)
    }

    /// A copy of form or tiling cell `id` whose own coordinates are those of the space
    /// patterns are placed in: what used to be drawn through `placement` is drawn through the
    /// identity instead.
    fn place_form(&mut self, id: usize, placement: Affine, depth: usize) -> Option<usize> {
        let key = (id, quantize(placement));
        if let Some(&new) = self.placed.get(&key) {
            return Some(new);
        }
        let new = self.doc.new_id();
        self.placed.insert(key, new);

        let obj = self.original.get(&id)?.clone();
        let dict = obj.dict.to_vec();
        let content = obj.content()?;
        let res = resources(&dict)?;
        let bbox_entry = entry(&dict, 0, b"BBox")?;
        let bbox: [f64; 4] = number_array(&dict[bbox_entry.start..bbox_entry.end])?
            .try_into()
            .ok()?;
        let (body, added) = self.rewrite(&content, &res, placement, depth, true)?;

        let [x0, y0, x1, y1] = bbox;
        let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(|[x, y]| {
            [
                placement[0] * x + placement[2] * y + placement[4],
                placement[1] * x + placement[3] * y + placement[5],
            ]
        });
        let min = |axis: usize| {
            corners
                .iter()
                .map(|c| c[axis])
                .fold(f64::INFINITY, f64::min)
        };
        let max = |axis: usize| {
            corners
                .iter()
                .map(|c| c[axis])
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let bounds = [min(0).floor(), min(1).floor(), max(0).ceil(), max(1).ceil()];
        if !bounds.iter().all(|v| v.is_finite()) {
            return None;
        }

        // The old bounding box still clips, now as a path under the old transform.
        let mut wrapped = Vec::with_capacity(body.len() + 128);
        let _ = writeln!(
            wrapped,
            "q\n{} cm\n{} re W n",
            nums(&placement),
            nums(&[x0, y0, x1 - x0, y1 - y0]),
        );
        wrapped.extend_from_slice(&body);
        wrapped.extend_from_slice(b"\nQ\n");

        let mut edits = resource_edits(&dict, &added)?;
        edits.push(Edit {
            start: bbox_entry.start,
            end: bbox_entry.end,
            text: format!("[{}]", nums(&bounds)).into_bytes(),
        });
        if let Some(matrix) = entry(&dict, 0, b"Matrix") {
            edits.push(Edit {
                start: matrix.key_start,
                end: matrix.end,
                text: Vec::new(),
            });
        }
        // A cell repeats every `XStep` by `YStep`. The cells that reach here are drawn once
        // (Skia makes them a tile larger than what they paint), and that is kept; a real
        // repeat keeps its rhythm as long as the placement does not turn it.
        let upright = placement[1].abs() < 1e-9 && placement[2].abs() < 1e-9;
        for (key, scale, size) in [
            (&b"XStep"[..], placement[0].abs(), bounds[2] - bounds[0]),
            (&b"YStep"[..], placement[3].abs(), bounds[3] - bounds[1]),
        ] {
            let Some(step) = entry(&dict, 0, key) else {
                continue;
            };
            let old: f64 = std::str::from_utf8(&dict[step.start..step.end])
                .ok()?
                .parse()
                .ok()?;
            let new_step = if upright {
                (old.abs() * scale).max(1e-3)
            } else {
                size + 2.0
            };
            edits.push(Edit {
                start: step.start,
                end: step.end,
                text: num(new_step).into_bytes(),
            });
        }
        let placed = obj.with_content(apply_edits(&dict, edits), &wrapped)?;
        self.doc.put(new, placed);
        Some(new)
    }

    /// A copy of `pattern` for a stream whose space is `to_base` away from the one the
    /// pattern was written for.
    fn move_pattern(&mut self, pattern: usize, to_base: Affine) -> usize {
        let key = (pattern, quantize(to_base));
        if let Some(&new) = self.moved_patterns.get(&key) {
            return new;
        }
        let new = self.doc.new_id();
        self.moved_patterns.insert(key, new);
        self.pattern_copies.push((new, pattern, to_base));
        new
    }

    /// Shrinks every soft-mask group that paints with a pattern and reaches past `page`
    /// (the smallest page's width and height) into the unit square, scaling it back with
    /// `/Matrix`, and moves its patterns with it.
    fn shrink_masks(&mut self, masks: &[usize], page: [f64; 2]) -> Option<()> {
        for &mask in masks {
            // As it stands now: forms it draws may already have been given new names.
            let Some(obj) = self.doc.objs.get(&mask).cloned() else {
                continue;
            };
            let dict = obj.dict.to_vec();
            let Some(res) = resources(&dict) else {
                continue;
            };
            if res.patterns.is_empty() || entry(&dict, 0, b"Matrix").is_some() {
                continue;
            }
            // Moving such a cell would give it a matrix again.
            let patterns: Vec<usize> = res.patterns.values().copied().collect();
            if patterns.into_iter().any(|p| self.is_composite_cell(p, 0)) {
                continue;
            }
            let Some(bbox_entry) = entry(&dict, 0, b"BBox") else {
                continue;
            };
            let Some([x0, y0, x1, y1]) = number_array(&dict[bbox_entry.start..bbox_entry.end])
                .and_then(|v| <[f64; 4]>::try_from(v).ok())
            else {
                continue;
            };
            let (w, h) = (x1 - x0, y1 - y0);
            if !w.is_finite() || !h.is_finite() || w < 1e-3 || h < 1e-3 || w.max(h) > 1_048_576.0 {
                continue;
            }
            if x0 >= 0.0 && y0 >= 0.0 && x1 <= page[0] && y1 <= page[1] {
                continue; // Quartz's clip takes nothing away
            }
            // A power of two keeps the scale and its inverse exact.
            let scale = 2.0_f64.powi(w.max(h).log2().ceil().max(0.0) as i32);
            let shrink = [1.0 / scale, 0.0, 0.0, 1.0 / scale, -x0 / scale, -y0 / scale];
            let content = obj.content()?;
            let (body, added) = self.rewrite(&content, &res, shrink, 0, false)?;
            let mut wrapped = Vec::with_capacity(body.len() + 96);
            let _ = writeln!(wrapped, "q\n{} cm", nums(&shrink));
            wrapped.extend_from_slice(&body);
            wrapped.extend_from_slice(b"\nQ\n");
            let mut edits = resource_edits(&dict, &added)?;
            edits.push(Edit {
                start: bbox_entry.start,
                end: bbox_entry.end,
                text: format!(
                    "[0 0 {}] /Matrix [{}]",
                    nums(&[w / scale, h / scale]),
                    nums(&[scale, 0.0, 0.0, scale, x0, y0])
                )
                .into_bytes(),
            });
            let shrunk = obj.with_content(apply_edits(&dict, edits), &wrapped)?;
            self.doc.put(mask, shrunk);
        }
        Some(())
    }

    fn copy_patterns(&mut self) -> Option<()> {
        for (new, old, to_base) in std::mem::take(&mut self.pattern_copies) {
            // A tiling pattern's cell may itself have been rewritten: copy it as it is now.
            let mut copy = self.doc.objs.get(&old)?.clone();
            let dict = copy.dict.to_vec();
            let matrix = format!("[{}]", nums(&mul(matrix_of(&dict)?, to_base))).into_bytes();
            let edit = match entry(&dict, 0, b"Matrix") {
                Some(e) => Edit {
                    start: e.start,
                    end: e.end,
                    text: matrix,
                },
                None => {
                    let at = skip_pdf_ws(&dict, 0) + 2;
                    let mut text = b"/Matrix ".to_vec();
                    text.extend_from_slice(&matrix);
                    text.push(b' ');
                    Edit {
                        start: at,
                        end: at,
                        text,
                    }
                }
            };
            copy.dict = Cow::Owned(apply_edits(&dict, vec![edit]));
            copy.raw = None;
            self.doc.put(new, copy);
        }
        Some(())
    }
}

/// Makes every form that paints with a pattern share the coordinates of the space its
/// patterns are placed in. `None` when some stream could not be read; the caller then starts
/// again from the file as written.
fn align_form_spaces(doc: &mut Doc<'_>) -> Option<()> {
    // Nothing to do, and nothing to read, without a form that has patterns among its resources.
    let any = doc.objs.values().any(|o| {
        o.stream.is_some()
            && name_is(&o.dict, b"Subtype", b"/Form")
            && resources(&o.dict).is_some_and(|r| !r.patterns.is_empty())
    });
    if !any {
        return Some(());
    }

    let mut ids: Vec<usize> = doc.order.clone();
    ids.sort_unstable();
    let mut pages: Vec<(usize, usize)> = Vec::new();
    let mut cells: Vec<usize> = Vec::new();
    let mut masks: HashSet<usize> = HashSet::new();
    for &id in &ids {
        let obj = &doc.objs[&id];
        collect_smask_form_ids(&obj.dict, &mut masks);
        if obj.stream.is_none() && name_is(&obj.dict, b"Type", b"/Page") {
            if let Some(content) = ref_at(&obj.dict, b"Contents") {
                pages.push((id, content));
            }
        } else if obj.stream.is_some() && name_is(&obj.dict, b"PatternType", b"1") {
            cells.push(id);
        }
    }
    let mut masks: Vec<usize> = masks.into_iter().collect();
    masks.sort_unstable();
    let mut smallest_page = [f64::INFINITY; 2];
    for (page, _) in &pages {
        let dict = &doc.objs[page].dict;
        let media = entry(dict, 0, b"MediaBox")
            .and_then(|e| number_array(&dict[e.start..e.end]))
            .and_then(|v| <[f64; 4]>::try_from(v).ok())?;
        smallest_page[0] = smallest_page[0].min(media[2] - media[0]);
        smallest_page[1] = smallest_page[1].min(media[3] - media[1]);
    }

    let original = doc.objs.clone();
    let mut aligner = Aligner {
        doc,
        uses_patterns: HashMap::new(),
        in_place: HashSet::new(),
        placed: HashMap::new(),
        pattern_copies: Vec::new(),
        moved_patterns: HashMap::new(),
        original,
    };
    // Each of these starts a space of its own, in every viewer: a page, the cell of a tiling
    // pattern, and the group of a soft mask.
    for (page, content) in pages {
        aligner.rewrite_stream(content, page, 0)?;
    }
    for cell in cells {
        aligner.rewrite_in_place(cell, 0)?;
    }
    for &mask in &masks {
        let Some(obj) = aligner.original.get(&mask) else {
            continue;
        };
        if matrix_of(&obj.dict).is_some_and(is_identity) {
            aligner.rewrite_in_place(mask, 0)?;
        }
    }
    aligner.shrink_masks(&masks, smallest_page)?;
    aligner.copy_patterns()
}

// ---------------------------------------------------------------------------------------------
// Text for glyphs the character map leaves out
// ---------------------------------------------------------------------------------------------

/// The glyph each character code of a simple (Type 3) font draws, read from the `/gXX` names
/// Skia gives the glyphs in `/Encoding /Differences`.
fn type3_glyphs(doc: &Doc<'_>, font: &[u8]) -> Option<HashMap<u32, u32>> {
    let encoding = entry(font, 0, b"Encoding")?;
    let (bytes, at): (Cow<'_, [u8]>, usize) = match parse_indirect_ref(font, encoding.start) {
        Some((id, _)) => (Cow::Owned(doc.objs.get(&id)?.dict.to_vec()), 0),
        None => (Cow::Borrowed(font), encoding.start),
    };
    let differences = entry(&bytes, at, b"Differences")?;
    let inner = bytes[differences.start..differences.end]
        .strip_prefix(b"[")?
        .strip_suffix(b"]")?;
    let mut glyphs = HashMap::new();
    let mut code = 0u32;
    for token in inner.split(|&b| is_pdf_ws(b)).filter(|t| !t.is_empty()) {
        match token.strip_prefix(b"/") {
            Some(name) => {
                if let Some(hex) = name.strip_prefix(b"g")
                    && let Some(glyph) = std::str::from_utf8(hex)
                        .ok()
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                {
                    glyphs.insert(code, glyph);
                }
                code += 1;
            }
            None => code = std::str::from_utf8(token).ok()?.parse().ok()?,
        }
    }
    Some(glyphs)
}

/// A `ToUnicode` CMap taken apart: what comes before and after its mappings, how many hex
/// digits a code is written with, and the UTF-16 text of each code.
struct ToUnicode {
    prefix_end: usize,
    suffix_start: usize,
    code_digits: usize,
    map: BTreeMap<u32, Vec<u16>>,
}

fn hex_token(b: &[u8], i: usize) -> Option<(&[u8], usize)> {
    let i = skip_pdf_ws(b, i);
    if b.get(i) != Some(&b'<') {
        return None;
    }
    let end = i + 1 + b[i + 1..].iter().position(|&c| c == b'>')?;
    Some((&b[i + 1..end], end + 1))
}

fn hex_units(hex: &[u8]) -> Option<Vec<u16>> {
    if hex.is_empty() || hex.len() % 4 != 0 {
        return None;
    }
    hex.chunks(4)
        .map(|c| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect()
}

fn parse_tounicode(s: &[u8]) -> Option<ToUnicode> {
    let find = |needle: &[u8], from: usize| {
        s[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let mut map = BTreeMap::new();
    let mut code_digits = 0;
    let mut prefix_end = None;
    let mut at = 0;
    let mut suffix_start = 0;
    while let Some(begin) = find(b"beginbf", at) {
        if prefix_end.is_none() {
            // The count before the keyword belongs to the section too.
            let mut p = begin;
            while p > 0 && is_pdf_ws(s[p - 1]) {
                p -= 1;
            }
            while p > 0 && s[p - 1].is_ascii_digit() {
                p -= 1;
            }
            prefix_end = Some(p);
        }
        let ranges = s[begin..].starts_with(b"beginbfrange");
        let (keyword, end_keyword): (&[u8], &[u8]) = if ranges {
            (b"beginbfrange", b"endbfrange")
        } else if s[begin..].starts_with(b"beginbfchar") {
            (b"beginbfchar", b"endbfchar")
        } else {
            return None;
        };
        let section_end = find(end_keyword, begin)?;
        let mut i = begin + keyword.len();
        loop {
            i = skip_pdf_ws(s, i);
            if i >= section_end {
                break;
            }
            let (first, next) = hex_token(s, i)?;
            code_digits = first.len();
            let low = u32::from_str_radix(std::str::from_utf8(first).ok()?, 16).ok()?;
            if ranges {
                let (last, next) = hex_token(s, next)?;
                let high = u32::from_str_radix(std::str::from_utf8(last).ok()?, 16).ok()?;
                let (text, next) = hex_token(s, next)?;
                let units = hex_units(text)?;
                if high < low || high - low > 0xFFFF {
                    return None;
                }
                for code in low..=high {
                    let mut units = units.clone();
                    let last = units.last_mut()?;
                    *last = last.checked_add((code - low) as u16)?;
                    map.insert(code, units);
                }
                i = next;
            } else {
                let (text, next) = hex_token(s, next)?;
                map.insert(low, hex_units(text)?);
                i = next;
            }
        }
        at = section_end + end_keyword.len();
        suffix_start = at;
    }
    Some(ToUnicode {
        prefix_end: prefix_end?,
        suffix_start,
        code_digits,
        map,
    })
}

/// Whether a `ToUnicode` entry says nothing useful: U+0000, or one private-use character.
fn is_gap(units: &[u16]) -> bool {
    match char::decode_utf16(units.iter().copied()).collect::<Result<Vec<char>, _>>() {
        Ok(chars) => match chars.as_slice() {
            [c] => {
                let c = *c as u32;
                c == 0 || matches!(c, 0xE000..=0xF8FF | 0xF_0000..=0xF_FFFD | 0x10_0000..=0x10_FFFD)
            }
            _ => false,
        },
        Err(_) => false,
    }
}

/// Fills the gaps in every font's `ToUnicode` table with what [`crate::glyph_text`] worked
/// out for the glyph.
fn fill_tounicode_gaps(doc: &mut Doc<'_>) {
    let mut ids: Vec<usize> = doc.order.clone();
    ids.sort_unstable();
    let mut done: HashSet<usize> = HashSet::new();
    for id in ids {
        let Some(font) = doc.objs.get(&id) else {
            continue;
        };
        if font.stream.is_some() || !name_is(&font.dict, b"Type", b"/Font") {
            continue;
        }
        let Some(table_id) = ref_at(&font.dict, b"ToUnicode") else {
            continue;
        };
        if !done.insert(table_id) {
            continue;
        }
        let font_dict = font.dict.to_vec();
        let type3 = name_is(&font_dict, b"Subtype", b"/Type3");
        // A Type 3 font is named by its descriptor, a composite font by `/BaseFont`.
        let name = if type3 {
            ref_at(&font_dict, b"FontDescriptor")
                .and_then(|d| doc.objs.get(&d))
                .and_then(|d| {
                    let e = entry(&d.dict, 0, b"FontName")?;
                    Some(d.dict[e.start + 1..e.end].to_vec())
                })
        } else {
            entry(&font_dict, 0, b"BaseFont").map(|e| font_dict[e.start + 1..e.end].to_vec())
        };
        let Some(name) = name.and_then(|n| String::from_utf8(n).ok()) else {
            continue;
        };
        let glyphs = if type3 {
            match type3_glyphs(doc, &font_dict) {
                Some(glyphs) => Some(glyphs),
                None => continue,
            }
        } else {
            None // composite fonts are written with the glyph number as the code
        };
        let Some(table) = doc.objs.get(&table_id) else {
            continue;
        };
        let Some(content) = table.content() else {
            continue;
        };
        let Some(mut parsed) = parse_tounicode(&content) else {
            continue;
        };
        let mut filled = false;
        for (&code, units) in parsed.map.iter_mut() {
            if !is_gap(units) {
                continue;
            }
            let glyph = match &glyphs {
                Some(glyphs) => glyphs.get(&code).copied(),
                None => Some(code),
            };
            if let Some(text) = glyph.and_then(|g| crate::glyph_text::text_for(&name, g)) {
                *units = text.encode_utf16().collect();
                filled = true;
            }
        }
        if !filled {
            continue;
        }
        let mut out = content[..parsed.prefix_end].to_vec();
        let entries: Vec<(&u32, &Vec<u16>)> = parsed.map.iter().collect();
        for chunk in entries.chunks(100) {
            let _ = writeln!(out, "{} beginbfchar", chunk.len());
            for (code, units) in chunk {
                let _ = write!(out, "<{:0width$X}> <", code, width = parsed.code_digits);
                for unit in units.iter() {
                    let _ = write!(out, "{unit:04X}");
                }
                out.extend_from_slice(b">\n");
            }
            out.extend_from_slice(b"endbfchar\n");
        }
        out.extend_from_slice(content[parsed.suffix_start..].trim_ascii_start());
        let table = table.clone();
        if let Some(new) = table.with_content(table.dict.to_vec(), &out) {
            doc.put(table_id, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PDF Skia writes for `body` on a 1920×1080 page, before any repair.
    fn raw_pdf(body: &str) -> Vec<u8> {
        let html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;\
             width:1920px;height:1080px;background:#fff}}</style></head><body>{body}</body></html>"
        );
        let mut doc = canvas_html::ArtboardDoc::from_html(html, None, [1920, 1080], 1.0).unwrap();
        let picture = crate::export::record_artboard_picture(&mut doc).unwrap();
        crate::export::write_pdf_raw(&[(picture, [1920, 1080])], "test", 90)
    }

    /// Every form that paints with a pattern, with the maps it is drawn through (from the
    /// form's own space to the space of the page, soft mask or pattern cell it belongs to).
    fn pattern_form_placements(pdf: &[u8]) -> Vec<(usize, Affine)> {
        fn walk(
            doc: &Doc<'_>,
            content: &[u8],
            res: &Resources,
            to_base: Affine,
            out: &mut Vec<(usize, Affine)>,
        ) {
            let mut ctm = IDENTITY;
            let mut saved = Vec::new();
            let mut operands: Vec<f64> = Vec::new();
            let mut name = None;
            let mut at = 0;
            while let Some((token, start, end)) = next_token(content, at).unwrap() {
                at = end;
                match token {
                    Token::Number(v) => operands.push(v),
                    Token::Name => name = Some((start, end)),
                    Token::Other => {}
                    Token::Operator => {
                        match &content[start..end] {
                            b"q" => saved.push(ctm),
                            b"Q" => ctm = saved.pop().unwrap(),
                            b"cm" => {
                                let m: Affine = operands[operands.len() - 6..].try_into().unwrap();
                                ctm = mul(m, ctm);
                            }
                            b"Do" => {
                                let (ns, ne) = name.unwrap();
                                let id = res.xobjects[&content[ns + 1..ne]];
                                let form = &doc.objs[&id];
                                if name_is(&form.dict, b"Subtype", b"/Form") {
                                    let placement =
                                        mul(matrix_of(&form.dict).unwrap(), mul(ctm, to_base));
                                    let inner = resources(&form.dict).unwrap();
                                    if !inner.patterns.is_empty() {
                                        out.push((id, placement));
                                    }
                                    walk(doc, &form.content().unwrap(), &inner, placement, out);
                                }
                            }
                            _ => {}
                        }
                        operands.clear();
                        name = None;
                    }
                }
            }
        }
        let doc = Doc::parse(pdf).unwrap();
        let mut out = Vec::new();
        for obj in doc.objs.values() {
            if obj.stream.is_none() && name_is(&obj.dict, b"Type", b"/Page") {
                let content = &doc.objs[&ref_at(&obj.dict, b"Contents").unwrap()];
                let res = resources(&obj.dict).unwrap();
                walk(&doc, &content.content().unwrap(), &res, IDENTITY, &mut out);
            }
        }
        out
    }

    /// A gradient and a photo-like background under `opacity`, and a background under a mask:
    /// the three things Quartz used to misplace.
    const LAYERS: &str = r#"
        <div style="position:absolute;left:560px;top:140px;width:800px;height:800px;
                    transform:rotate(-8deg);opacity:.9;
                    background:linear-gradient(90deg,#c0392b,#f1c40f 30%,#2ecc71)"></div>
        <div style="position:absolute;left:60px;top:140px;width:400px;height:400px;
                    background:radial-gradient(circle at 25% 25%,#fff,#c0392b 40%,#000);
                    mask-image:linear-gradient(transparent,black 10%)"></div>"#;

    #[test]
    fn a_form_that_paints_with_a_pattern_is_drawn_in_the_page_s_own_coordinates() {
        let raw = raw_pdf(LAYERS);
        let before = pattern_form_placements(&raw);
        assert!(
            before.iter().any(|(_, placement)| !is_identity(*placement)),
            "Skia no longer draws a layer's gradient in a form of its own: {before:?}"
        );

        let repaired = repair(raw.clone());
        assert_ne!(repaired, raw);
        let after = pattern_form_placements(&repaired);
        assert!(!after.is_empty());
        for (id, placement) in &after {
            assert!(
                is_identity(*placement),
                "form {id} still has a space of its own: {placement:?}"
            );
        }

        // Repairing the repaired file finds nothing left to do.
        let mut doc = Doc::parse(&repaired).unwrap();
        align_form_spaces(&mut doc).unwrap();
        assert!(!doc.changed);
    }

    /// Soft-mask groups that paint with a pattern and reach past a 960×540 pt page.
    fn oversized_pattern_masks(pdf: &[u8]) -> Vec<usize> {
        let doc = Doc::parse(pdf).unwrap();
        let mut masks = HashSet::new();
        for obj in doc.objs.values() {
            collect_smask_form_ids(&obj.dict, &mut masks);
        }
        let mut out: Vec<usize> = masks
            .into_iter()
            .filter(|id| {
                let dict = &doc.objs[id].dict;
                let bbox = entry(dict, 0, b"BBox").unwrap();
                let b = number_array(&dict[bbox.start..bbox.end]).unwrap();
                let fits = b[0] >= 0.0 && b[1] >= 0.0 && b[2] <= 960.0 && b[3] <= 540.0;
                !resources(dict).unwrap().patterns.is_empty() && !fits
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// A gradient with transparency inside a layer: Skia writes it as a tiling cell that sets
    /// a soft mask holding a gradient, in the layer's 150 dpi space.
    #[test]
    fn a_soft_mask_that_paints_with_a_pattern_fits_the_page() {
        let raw = raw_pdf(
            r##"<svg width="1920" height="1080" viewBox="0 0 1920 1080"
                     style="position:absolute;left:0;top:0;opacity:.9">
                  <defs><radialGradient id="glass">
                    <stop offset=".89" stop-color="#101419" stop-opacity="0"/>
                    <stop offset="1" stop-color="#fff" stop-opacity=".29"/>
                  </radialGradient></defs>
                  <circle cx="1615" cy="545" r="300" fill="url(#glass)"/>
                </svg>"##,
        );
        assert!(
            !oversized_pattern_masks(&raw).is_empty(),
            "Skia no longer writes this as a mask in the layer's own space"
        );
        let repaired = repair(raw);
        assert_eq!(oversized_pattern_masks(&repaired), Vec::<usize>::new());

        // The cell that holds the mask and the gradient has no matrix of its own: Quartz
        // places what is inside a cell this large as if the matrix were not there.
        let doc = Doc::parse(&repaired).unwrap();
        let mut cells = 0;
        for (id, obj) in &doc.objs {
            let composite = obj.stream.is_some()
                && name_is(&obj.dict, b"PatternType", b"1")
                && resources(&obj.dict).is_some_and(|r| !r.patterns.is_empty());
            if composite {
                cells += 1;
                assert!(
                    matrix_of(&obj.dict).is_some_and(is_identity),
                    "cell {id} has a matrix"
                );
            }
        }
        assert!(cells > 0);
        for (id, placement) in pattern_form_placements(&repaired) {
            assert!(is_identity(placement), "form {id}: {placement:?}");
        }

        // Repairing the repaired file finds nothing left to do.
        let mut doc = Doc::parse(&repaired).unwrap();
        align_form_spaces(&mut doc).unwrap();
        assert!(!doc.changed);
    }

    /// What Skia's 32-bit positions do past 2 GB, on a small file: every position in the
    /// table is right only modulo 512 here, and sign-extended the way Skia prints them.
    #[test]
    fn positions_that_wrapped_around_are_put_back() {
        let pdf = raw_pdf(r#"<p style="font:40px Arial">Positions</p>"#);
        let parts = split_pdf(&pdf).unwrap();
        assert!(pdf.len() > 3 * 512, "too small to wrap more than once");
        let wrap = |at: usize| (at % 512) as u64 | 0xFFFF_FFFF_0000_0000;

        let mut at = parts.header.len();
        let mut wrapped = pdf[..at].to_vec();
        let mut table = vec!["0000000000 65535 f \n".to_owned(); parts.count];
        for (id, bytes) in &parts.objects {
            table[*id] = format!("{:020} 00000 n \n", wrap(at));
            wrapped.extend_from_slice(bytes);
            at += bytes.len();
        }
        let _ = write!(wrapped, "xref\n0 {}\n{}", parts.count, table.concat());
        wrapped.extend_from_slice(parts.trailer);
        let _ = write!(wrapped, "startxref\n{}\n%%EOF\n", wrap(at));
        assert!(split_pdf(&wrapped).is_none());

        let (xref_at, offsets, trailer) = unwrapped_xref(&wrapped, 512).unwrap();
        wrapped.truncate(xref_at);
        finish_pdf(&mut wrapped, &offsets, &trailer);
        let restored = split_pdf(&wrapped).unwrap();
        assert_eq!(restored.objects, parts.objects);
        assert_eq!(restored.count, parts.count);
        assert_eq!(restored.trailer.trim_ascii(), parts.trailer.trim_ascii());

        // A position no object stands at is not guessed.
        let broken = String::from_utf8_lossy(&wrapped).replacen("2 0 obj", "2 0 xbj", 1);
        assert!(unwrapped_xref(broken.as_bytes(), 512).is_none());
    }

    #[test]
    fn a_page_without_layers_is_left_as_skia_wrote_it() {
        let raw = raw_pdf(
            r#"<div style="width:800px;height:400px;background:linear-gradient(#c0392b,#2ecc71)">
               </div>"#,
        );
        let mut doc = Doc::parse(&raw).unwrap();
        align_form_spaces(&mut doc).unwrap();
        assert!(!doc.changed);
    }

    /// San Francisco swaps in a raised colon between digits, a glyph its character map does
    /// not list: without the repair `12:30` copies out of the PDF as `12 30`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_glyph_reached_only_by_substitution_keeps_its_text() {
        fn gaps(pdf: &[u8]) -> usize {
            let doc = Doc::parse(pdf).unwrap();
            doc.objs
                .values()
                .filter_map(|obj| parse_tounicode(&obj.content()?))
                .map(|table| table.map.values().filter(|units| is_gap(units)).count())
                .sum()
        }
        let raw = raw_pdf(r#"<p style="font:48px -apple-system">Time 12:30</p>"#);
        assert!(gaps(&raw) > 0, "Skia now names the glyph by itself");
        let repaired = repair(raw);
        assert_eq!(gaps(&repaired), 0);

        let doc = Doc::parse(&repaired).unwrap();
        let colon = doc
            .objs
            .values()
            .filter_map(|obj| parse_tounicode(&obj.content()?))
            .any(|table| table.map.values().any(|units| units == &[u16::from(b':')]));
        assert!(colon, "the colon between the digits is a colon again");
    }

    #[test]
    fn maps_compose_in_the_order_they_are_applied() {
        let scale = [2.0, 0.0, 0.0, 2.0, 0.0, 0.0];
        let shift = [1.0, 0.0, 0.0, 1.0, 10.0, 0.0];
        // Scale then shift: (1, 0) → (2, 0) → (12, 0).
        assert_eq!(mul(scale, shift), [2.0, 0.0, 0.0, 2.0, 10.0, 0.0]);
        // Shift then scale: (1, 0) → (11, 0) → (22, 0).
        assert_eq!(mul(shift, scale), [2.0, 0.0, 0.0, 2.0, 20.0, 0.0]);
        let m = [0.48, 0.1, -0.2, -0.48, 529.0, 91.0];
        assert!(is_identity(mul(m, invert(m).unwrap())));
        assert!(invert([1.0, 2.0, 2.0, 4.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn dictionary_entries_are_found_at_the_top_level_only() {
        let d = b"<</Type /XObject /Resources <</Pattern <</P5 5 0 R>> /XObject <</X6 6 0 R /X7 7 0 R>>>> /BBox [0 0 834 835] /Length 12>>";
        let bbox = entry(d, 0, b"BBox").unwrap();
        assert_eq!(&d[bbox.start..bbox.end], b"[0 0 834 835]");
        assert!(entry(d, 0, b"Pattern").is_none());
        let res = resources(d).unwrap();
        assert_eq!(res.patterns.get(&b"P5"[..]), Some(&5));
        assert_eq!(res.xobjects.len(), 2);
        assert_eq!(matrix_of(d), Some(IDENTITY));
    }

    #[test]
    fn resources_are_added_beside_the_ones_already_there() {
        let d = b"<</Resources <</Pattern <</P5 5 0 R>>>> /Length 1>>";
        let added = vec![
            (Kind::Pattern, "NK9".to_string(), 9),
            (Kind::XObject, "NK8".to_string(), 8),
        ];
        let out = apply_edits(d, resource_edits(d, &added).unwrap());
        let res = resources(&out).unwrap();
        assert_eq!(res.patterns.get(&b"NK9"[..]), Some(&9));
        assert_eq!(res.patterns.get(&b"P5"[..]), Some(&5));
        assert_eq!(res.xobjects.get(&b"NK8"[..]), Some(&8));

        let bare = b"<</Length 1>>";
        let out = apply_edits(bare, resource_edits(bare, &added).unwrap());
        let res = resources(&out).unwrap();
        assert_eq!(res.patterns.get(&b"NK9"[..]), Some(&9));
        assert_eq!(res.xobjects.get(&b"NK8"[..]), Some(&8));
    }

    #[test]
    fn a_tounicode_table_is_read_from_single_entries_and_ranges() {
        let cmap = b"/CIDInit /ProcSet findresource begin\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n2 beginbfchar\n<D1> <0000>\n<EF> <003A>\nendbfchar\n1 beginbfrange\n<5B> <5D> <0030>\nendbfrange\nendcmap\nend\n";
        let parsed = parse_tounicode(cmap).unwrap();
        assert_eq!(parsed.code_digits, 2);
        assert_eq!(parsed.map[&0xD1], vec![0]);
        assert_eq!(parsed.map[&0x5B], vec![0x30]);
        assert_eq!(parsed.map[&0x5D], vec![0x32]);
        assert!(cmap[..parsed.prefix_end].ends_with(b"endcodespacerange\n"));
        assert!(
            cmap[parsed.suffix_start..]
                .trim_ascii_start()
                .starts_with(b"endcmap")
        );
        assert!(is_gap(&[0]));
        assert!(is_gap(&[0xE088]));
        assert!(!is_gap(&[0x2D]));
        assert!(!is_gap(&[0x66, 0x69]));
    }
}
