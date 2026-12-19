//! Selectable PDF compression and optimization built on top of Skia's classic-xref PDF output.
//!
//! Three modes are supported (the macOS Quartz `/SMask` Form `/BBox` fix runs in every mode):
//! - [`PdfCompression::Original`]: current full-quality export (no extra lossy encoding or
//!   downsampling).
//! - [`PdfCompression::Lossless`]: preserves exact image data, resolution, and baseline JPEG
//!   bytes (never repacking JPEGs into progressive streams, which alters macOS Quartz rendering);
//!   re-deflates eligible non-JPEG streams with maximum zlib compression, compacts insignificant
//!   dictionary whitespace, iteratively deduplicates equivalent resources, drops unreferenced
//!   objects, and renumbers remaining objects densely.
//! - [`PdfCompression::Share`]: opt-in photographic optimization. Downscales oversized opaque RGB
//!   photos with Lanczos3 to fit 2880×1620 (75% of 4K, orientation-aware, never upscaling),
//!   encodes them once as optimized baseline JPEG (quality 86, 4:2:0) via Skia's libjpeg-turbo
//!   encoder, skips small/already-efficient assets, QR codes, line art, masks, and transparent
//!   images, keeps smaller originals, and then runs the lossless compaction pass.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{Read, Write};
use std::str::FromStr;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};
use skia_safe::jpeg_encoder::{self, AlphaOption, Downsample};
use skia_safe::{AlphaType, ColorType, ImageInfo, Pixmap};

use crate::export::{
    FormFilter, MAX_DEDUP_PDF_OBJECTS, collect_smask_form_ids, is_pdf_boundary, is_pdf_delim,
    is_pdf_ws, locate_object_stream, parse_ascii_usize, parse_indirect_ref, rewrite_pdf_refs,
    skip_pdf_opaque, skip_pdf_ws,
};

/// Maximum decompressed size of any single PDF stream inspected during optimization (128 MiB).
const MAX_STREAM_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum target dimensions in [`PdfCompression::Share`] (75% of 4K, orientation-aware).
pub(crate) const SHARE_MAX_LONG_EDGE: u32 = 2880;
pub(crate) const SHARE_MAX_SHORT_EDGE: u32 = 1620;

/// Baseline JPEG quality for photographic RGB images in [`PdfCompression::Share`].
pub(crate) const SHARE_JPEG_QUALITY: u32 = 86;

/// Baseline JPEG quality matching Skia's default `Original` encoder when preserving smooth
/// grayscale `ExtGState /SMask` blur masks emitted at `encoding_quality = 101` in `Share` mode.
const SHARE_BLUR_MASK_JPEG_QUALITY: u32 = 90;

/// Minimum dimensions and encoded byte size for a photographic image to be re-encoded in `Share`.
const SHARE_MIN_EDGE: u32 = 160;
const SHARE_MIN_PIXELS: u64 = 65_536;
const SHARE_MIN_BYTES: usize = 16_384;

/// Already-JPEG streams within `2880×1620` at or below this bytes-per-pixel ratio are treated as
/// already efficient and left untouched to avoid double lossy re-encoding.
const SHARE_ALREADY_EFFICIENT_BPP: f64 = 0.30;

/// Minimum dimensions/size for re-encoding a smooth grayscale `ExtGState /SMask` blur mask.
const MASK_MIN_PIXELS: u64 = 32_768;
const MASK_MIN_BYTES: usize = 16_384;

/// Maximum number of deduplication fixed-point iterations in [`PdfCompression::Lossless`].
const MAX_DEDUP_PASSES: usize = 8;

/// Overhead of inserting `/Filter/FlateDecode` into an uncompressed stream dictionary.
const FLATE_DICT_OVERHEAD: usize = 20;

/// Selectable PDF export compression mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfCompression {
    /// Current full-quality export with no extra lossy encoding or downsampling.
    #[default]
    Original,
    /// Preserve image data and resolution; deduplicate equivalent resources and compact PDF
    /// objects/streams losslessly (pixel-identical on macOS Quartz).
    Lossless,
    /// Opt-in photographic optimization: Lanczos3 downscale to fit 2880×1620 (no upscaling),
    /// optimized baseline JPEG q86 (4:2:0), skipping QR codes, line art, small assets, masks,
    /// and transparency, plus lossless compaction.
    Share,
}

impl PdfCompression {
    /// All supported modes in presentation order.
    pub const ALL: [Self; 3] = [Self::Original, Self::Lossless, Self::Share];

    /// Canonical CLI/API/JSON identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Lossless => "lossless",
            Self::Share => "share",
        }
    }

    /// Short human-readable label for menus and status messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Lossless => "Lossless optimize",
            Self::Share => "Share (smaller file)",
        }
    }

    /// Concise user-facing explanation of the mode.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Original => {
                "Current full-quality export; no extra lossy encoding or downsampling."
            }
            Self::Lossless => {
                "Keeps image bytes and resolution; deduplicates resources and compacts streams."
            }
            Self::Share => {
                "Fits photos to 2880×1620 (Lanczos3, baseline JPEG q86 4:2:0); keeps QR/line art/masks."
            }
        }
    }
}

impl fmt::Display for PdfCompression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PdfCompression {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "original" => Ok(Self::Original),
            "lossless" => Ok(Self::Lossless),
            "share" => Ok(Self::Share),
            other => Err(format!(
                "invalid PDF compression mode {other:?} (expected original, lossless, or share)"
            )),
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct OptimizeStats {
    pub(crate) kept_skia_flate_rgb_bytes: u64,
    pub(crate) resized_photo_pixels: u64,
}

/// Applies the requested compression pass to a classic-xref PDF that has already had its
/// macOS Quartz `/SMask` Form `/BBox` fix applied. Falls back to returning `pdf` unchanged on any
/// unsupported PDF construct (encrypted files, incremental updates, xref streams, or indirect
/// stream `/Length`).
#[cfg(test)]
pub(crate) fn optimize_pdf(
    pdf: Vec<u8>,
    mode: PdfCompression,
    reencode_smooth_gray_masks: bool,
) -> Vec<u8> {
    optimize_pdf_with_stats(pdf, mode, reencode_smooth_gray_masks).0
}

pub(crate) fn optimize_pdf_with_stats(
    pdf: Vec<u8>,
    mode: PdfCompression,
    from_skia_lossless: bool,
) -> (Vec<u8>, OptimizeStats) {
    let mut stats = OptimizeStats::default();
    if mode == PdfCompression::Original {
        return (pdf, stats);
    }
    let Some(mut doc) = ParsedPdf::parse(&pdf) else {
        return (pdf, stats);
    };

    if mode == PdfCompression::Share {
        // Dedup identical raw streams first so repeated 4K photos are resized/encoded only once.
        dedup_objects(&mut doc, false);
        stats = share_optimize_images(&mut doc, from_skia_lossless);
    }

    let before_lossless = (mode == PdfCompression::Share).then(|| doc.serialize());
    let lossless_changed = lossless_compact(&mut doc);

    if mode == PdfCompression::Lossless && !lossless_changed {
        return (pdf, stats);
    }

    let out = doc.serialize();
    let final_pdf = match mode {
        PdfCompression::Original => pdf,
        PdfCompression::Lossless => {
            if out.len() <= pdf.len() {
                out
            } else {
                pdf
            }
        }
        PdfCompression::Share => match before_lossless {
            Some(pre) if out.len() > pre.len() => pre,
            _ => out,
        },
    };
    (final_pdf, stats)
}

// ---------------------------------------------------------------------------------------------
// Classic-xref PDF parser / serializer
// ---------------------------------------------------------------------------------------------

struct PdfObj {
    id: usize,
    /// Object dictionary or value body (for streams, everything before `stream`).
    body: Vec<u8>,
    /// Direct-length raw stream payload, if any.
    stream: Option<Vec<u8>>,
}

struct ParsedPdf {
    header: Vec<u8>,
    count: usize,
    objs: Vec<PdfObj>,
    /// Dictionary bytes of the trailer (starting with `<<` and ending with `>>`).
    trailer_dict: Vec<u8>,
}

impl ParsedPdf {
    fn parse(pdf: &[u8]) -> Option<Self> {
        let trimmed = pdf.trim_ascii_end();
        let before_eof = trimmed.strip_suffix(b"%%EOF")?.trim_ascii_end();
        let mut num_start = before_eof.len();
        while num_start > 0 && before_eof[num_start - 1].is_ascii_digit() {
            num_start -= 1;
        }
        let xref_offset: usize = std::str::from_utf8(&before_eof[num_start..])
            .ok()?
            .parse()
            .ok()?;
        let before_num = before_eof[..num_start].trim_ascii_end();
        let startxref_pos = before_num.strip_suffix(b"startxref")?.len();
        if xref_offset >= startxref_pos || !pdf[xref_offset..].starts_with(b"xref") {
            return None;
        }

        let mut pos = xref_offset + 4;
        if !pdf.get(pos).is_some_and(|&b| is_pdf_ws(b)) {
            return None;
        }
        pos = skip_pdf_ws(pdf, pos);
        let (first_id, after_first) = parse_ascii_usize(pdf, pos)?;
        if first_id != 0 {
            return None;
        }
        pos = skip_pdf_ws(pdf, after_first);
        let (count, after_count) = parse_ascii_usize(pdf, pos)?;
        if !(2..=MAX_DEDUP_PDF_OBJECTS).contains(&count) {
            return None;
        }
        pos = skip_pdf_ws(pdf, after_count);

        let mut live: Vec<(usize, usize)> = Vec::with_capacity(count);
        for id in 0..count {
            let (off, a) = parse_ascii_usize(pdf, pos)?;
            let g_start = skip_pdf_ws(pdf, a);
            let (generation, b) = parse_ascii_usize(pdf, g_start)?;
            let f_start = skip_pdf_ws(pdf, b);
            let flag = *pdf.get(f_start)?;
            pos = skip_pdf_ws(pdf, f_start + 1);
            match flag {
                b'n' => {
                    if id == 0 || generation != 0 || off >= xref_offset {
                        return None;
                    }
                    live.push((id, off));
                }
                b'f' => {}
                _ => return None,
            }
        }
        if live.is_empty() || !pdf[pos..].starts_with(b"trailer") || pos >= startxref_pos {
            return None;
        }
        let after_trailer = skip_pdf_ws(pdf, pos + 7);
        let trailer_raw = pdf[after_trailer..startxref_pos].trim_ascii();
        let trailer_entries = parse_dict_entries(trailer_raw)?;
        for (k, _) in &trailer_entries {
            if matches!(k.as_slice(), b"/Encrypt" | b"/Prev" | b"/XRefStm") {
                return None;
            }
        }

        live.sort_unstable_by_key(|&(_, off)| off);
        if live.windows(2).any(|w| w[0].1 >= w[1].1) {
            return None;
        }
        let header = pdf[..live[0].1].to_vec();

        let mut objs = Vec::with_capacity(live.len());
        for (idx, &(id, off)) in live.iter().enumerate() {
            let end = live.get(idx + 1).map_or(xref_offset, |&(_, next)| next);
            let raw = &pdf[off..end];
            let (hdr_id, a) = parse_ascii_usize(raw, 0)?;
            let b = skip_pdf_ws(raw, a);
            let (hdr_gen, c) = parse_ascii_usize(raw, b)?;
            let d = skip_pdf_ws(raw, c);
            if hdr_id != id || hdr_gen != 0 || !raw[d..].starts_with(b"obj") {
                return None;
            }
            let body_start = d + 3;
            if raw.get(body_start).is_some_and(|&b| !is_pdf_boundary(b)) {
                return None;
            }
            match locate_object_stream(raw, body_start).ok()? {
                Some((dict, s, e)) => {
                    objs.push(PdfObj {
                        id,
                        body: dict.to_vec(),
                        stream: Some(raw[s..e].to_vec()),
                    });
                }
                None => {
                    let body = strip_endobj(&raw[body_start..])?;
                    objs.push(PdfObj {
                        id,
                        body: body.to_vec(),
                        stream: None,
                    });
                }
            }
        }

        Some(Self {
            header,
            count,
            objs,
            trailer_dict: trailer_raw.to_vec(),
        })
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.header.len() + self.objs.len() * 64);
        out.extend_from_slice(&self.header);
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        let mut offsets: Vec<Option<usize>> = vec![None; self.count];
        for obj in &self.objs {
            if obj.id == 0 || obj.id >= self.count {
                continue;
            }
            offsets[obj.id] = Some(out.len());
            let _ = writeln!(out, "{} 0 obj", obj.id);
            out.extend_from_slice(&obj.body);
            if let Some(payload) = &obj.stream {
                out.extend_from_slice(b"\nstream\n");
                out.extend_from_slice(payload);
                out.extend_from_slice(b"\nendstream\nendobj\n");
            } else {
                out.extend_from_slice(b"\nendobj\n");
            }
        }
        let xref_offset = out.len();
        let free_ids: Vec<usize> = (0..self.count).filter(|&i| offsets[i].is_none()).collect();
        let mut next_free = vec![0usize; self.count];
        for pair in free_ids.windows(2) {
            next_free[pair[0]] = pair[1];
        }
        let _ = writeln!(out, "xref");
        let _ = writeln!(out, "0 {}", self.count);
        for id in 0..self.count {
            match offsets[id] {
                Some(off) => {
                    let _ = write!(out, "{off:010} 00000 n \n");
                }
                None => {
                    let _ = write!(out, "{:010} 65535 f \n", next_free[id]);
                }
            }
        }
        out.extend_from_slice(b"trailer\n");
        out.extend_from_slice(&self.trailer_dict);
        let _ = write!(out, "\nstartxref\n{xref_offset}\n%%EOF\n");
        out
    }
}

fn strip_endobj(slice: &[u8]) -> Option<&[u8]> {
    let trimmed = slice.trim_ascii();
    let before = trimmed.strip_suffix(b"endobj")?;
    if before.last().is_some_and(|&b| !is_pdf_boundary(b)) {
        return None;
    }
    Some(before.trim_ascii())
}

// ---------------------------------------------------------------------------------------------
// PDF dictionary parsing, compaction, canonicalization, and reference rewriting
// ---------------------------------------------------------------------------------------------

fn skip_pdf_value(bytes: &[u8], start: usize) -> Option<usize> {
    let i = skip_pdf_ws(bytes, start);
    let first = *bytes.get(i)?;
    if bytes[i..].starts_with(b"<<") {
        let mut j = i + 2;
        let mut depth = 1usize;
        while j < bytes.len() && depth > 0 {
            if let Some(next) = skip_pdf_opaque(bytes, j) {
                j = next;
            } else if bytes[j..].starts_with(b"<<") {
                depth += 1;
                j += 2;
            } else if bytes[j..].starts_with(b">>") {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return (depth == 0).then_some(j);
    }
    if first == b'[' {
        let mut j = i + 1;
        let mut depth = 1usize;
        while j < bytes.len() && depth > 0 {
            if let Some(next) = skip_pdf_opaque(bytes, j) {
                j = next;
            } else if bytes[j..].starts_with(b"<<") || bytes[j..].starts_with(b">>") {
                j += 2;
            } else if bytes[j] == b'[' {
                depth += 1;
                j += 1;
            } else if bytes[j] == b']' {
                depth -= 1;
                j += 1;
            } else {
                j += 1;
            }
        }
        return (depth == 0).then_some(j);
    }
    if let Some(next) = skip_pdf_opaque(bytes, i) {
        if first == b'%' {
            return skip_pdf_value(bytes, next);
        }
        return Some(next);
    }
    if first.is_ascii_digit()
        && let Some((_, ref_end)) = parse_indirect_ref(bytes, i)
    {
        return Some(ref_end);
    }
    if is_pdf_delim(first) {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && !is_pdf_boundary(bytes[j]) {
        j += 1;
    }
    Some(j)
}

fn parse_dict_entries(dict: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let trimmed = dict.trim_ascii();
    if !trimmed.starts_with(b"<<") {
        return None;
    }
    let mut i = 2usize;
    let mut entries = Vec::new();
    while i < trimmed.len() {
        i = skip_pdf_ws(trimmed, i);
        if trimmed[i..].starts_with(b"%") {
            i = skip_pdf_opaque(trimmed, i)?;
            continue;
        }
        if trimmed[i..].starts_with(b">>") {
            let rest = skip_pdf_ws(trimmed, i + 2);
            return (rest == trimmed.len()).then_some(entries);
        }
        if trimmed.get(i) != Some(&b'/') {
            return None;
        }
        let key_end = skip_pdf_opaque(trimmed, i)?;
        let key = trimmed[i..key_end].to_vec();
        let val_start = skip_pdf_ws(trimmed, key_end);
        let val_end = skip_pdf_value(trimmed, val_start)?;
        entries.push((key, trimmed[val_start..val_end].trim_ascii().to_vec()));
        i = val_end;
    }
    None
}

fn build_dict(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 16 + 4);
    out.extend_from_slice(b"<<");
    for (key, val) in entries {
        out.extend_from_slice(key);
        if val.first().is_some_and(|&b| !is_pdf_delim(b)) {
            out.push(b' ');
        }
        out.extend_from_slice(val);
    }
    out.extend_from_slice(b">>");
    out
}

fn set_dict_entry(entries: &mut Vec<(Vec<u8>, Vec<u8>)>, key: &[u8], val: Vec<u8>) {
    if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k.as_slice() == key) {
        *existing = val;
    } else {
        entries.push((key.to_vec(), val));
    }
}

fn remove_dict_entry(entries: &mut Vec<(Vec<u8>, Vec<u8>)>, key: &[u8]) {
    entries.retain(|(k, _)| k.as_slice() != key);
}

fn find_dict_entry<'a>(entries: &'a [(Vec<u8>, Vec<u8>)], key: &[u8]) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|(k, _)| k.as_slice() == key)
        .map(|(_, v)| v.as_slice())
}

/// Removes comments and collapses insignificant inter-token whitespace outside strings and `/Name`
/// tokens, preserving a single ASCII space whenever two adjacent tokens are both non-delimiters
/// (so `/Length 42`, `1 0 R`, and `true false` remain strictly valid per PDF 32000-1 §7.2.2).
fn compact_pdf_tokens(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut pending_ws = false;
    while i < bytes.len() {
        let b = bytes[i];
        if is_pdf_ws(b) {
            pending_ws = true;
            i += 1;
            continue;
        }
        if b == b'%' {
            pending_ws = true;
            i = skip_pdf_opaque(bytes, i).unwrap_or(bytes.len());
            continue;
        }
        let next_is_delim = is_pdf_delim(b);
        if pending_ws && !next_is_delim && out.last().is_some_and(|&prev| !is_pdf_delim(prev)) {
            out.push(b' ');
        }
        pending_ws = false;
        if bytes[i..].starts_with(b"<<") || bytes[i..].starts_with(b">>") {
            out.extend_from_slice(&bytes[i..i + 2]);
            i += 2;
        } else if let Some(next) = skip_pdf_opaque(bytes, i) {
            out.extend_from_slice(&bytes[i..next]);
            i = next;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

/// Produces a key-order-insensitive canonical byte key for a compacted PDF object body (used only
/// for equivalence comparison, never written directly to the output file).
fn canonicalize_pdf_value(bytes: &[u8], depth: usize) -> Vec<u8> {
    if depth < 8
        && bytes.starts_with(b"<<")
        && let Some(entries) = parse_dict_entries(bytes)
    {
        let mut canon: Vec<(Vec<u8>, Vec<u8>)> = entries
            .into_iter()
            .map(|(k, v)| (k, canonicalize_pdf_value(&v, depth + 1)))
            .collect();
        canon.sort_unstable();
        return build_dict(&canon);
    }
    bytes.to_vec()
}

fn collect_refs(bytes: &[u8], out: &mut HashSet<usize>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<<") || bytes[i..].starts_with(b">>") {
            i += 2;
        } else if let Some(next) = skip_pdf_opaque(bytes, i) {
            i = next;
        } else if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_boundary(bytes[i - 1])) {
            if let Some((id, end)) = parse_indirect_ref(bytes, i) {
                out.insert(id);
                i = end;
            } else {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
        } else {
            i += 1;
        }
    }
}

fn apply_remap(bytes: &[u8], remap: &HashMap<usize, usize>) -> Vec<u8> {
    if remap.is_empty() {
        return bytes.to_vec();
    }
    let mut out = Vec::with_capacity(bytes.len());
    rewrite_pdf_refs(bytes, remap, &mut out);
    out
}

fn parse_filter(val: Option<&[u8]>) -> FormFilter {
    let Some(v) = val.map(str_trim_bytes) else {
        return FormFilter::None;
    };
    if v == b"/FlateDecode" {
        return FormFilter::Flate;
    }
    if v.starts_with(b"[") && v.ends_with(b"]") {
        let inner = str_trim_bytes(&v[1..v.len() - 1]);
        if inner == b"/FlateDecode" {
            return FormFilter::Flate;
        }
    }
    FormFilter::Unsupported
}

fn str_trim_bytes(b: &[u8]) -> &[u8] {
    b.trim_ascii()
}

// ---------------------------------------------------------------------------------------------
// Lossless optimization pass
// ---------------------------------------------------------------------------------------------

fn is_structural_pdf_object(body: &[u8]) -> bool {
    let Some(entries) = parse_dict_entries(body) else {
        return false;
    };
    if find_dict_entry(&entries, b"/Parent").is_some() {
        return true;
    }
    matches!(
        find_dict_entry(&entries, b"/Type"),
        Some(
            b"/Page"
                | b"/Pages"
                | b"/Catalog"
                | b"/Annot"
                | b"/Outlines"
                | b"/StructTreeRoot"
                | b"/StructElem"
                | b"/Metadata"
                | b"/OCG"
                | b"/OCMD"
        )
    )
}

fn inflate_zlib(payload: &[u8], max_bytes: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut decoder = ZlibDecoder::new(payload).take(max_bytes + 1);
    decoder.read_to_end(&mut out).ok()?;
    if out.len() as u64 > max_bytes {
        return None;
    }
    Some(out)
}

fn deflate_zlib_best(raw: &[u8]) -> Option<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(raw).ok()?;
    enc.finish().ok()
}

fn lossless_compact(doc: &mut ParsedPdf) -> bool {
    let mut changed = false;

    // 1. Compress uncompressed non-image streams and re-deflate FlateDecode streams with
    //    Compression::best(), keeping only strictly smaller payloads. Never touch DCTDecode or
    //    any other image filter, nor streams with /DecodeParms.
    for obj in &mut doc.objs {
        let Some(payload) = obj.stream.as_mut() else {
            continue;
        };
        let Some(mut entries) = parse_dict_entries(&obj.body) else {
            continue;
        };
        if find_dict_entry(&entries, b"/DecodeParms").is_some() {
            continue;
        }
        let is_image = find_dict_entry(&entries, b"/Subtype") == Some(b"/Image");
        match parse_filter(find_dict_entry(&entries, b"/Filter")) {
            FormFilter::None
                if !is_image
                    && payload.len() >= 32
                    && (payload.len() as u64) <= MAX_STREAM_BYTES =>
            {
                if let Some(best) = deflate_zlib_best(payload)
                    && best.len() + FLATE_DICT_OVERHEAD < payload.len()
                {
                    set_dict_entry(&mut entries, b"/Filter", b"/FlateDecode".to_vec());
                    set_dict_entry(
                        &mut entries,
                        b"/Length",
                        best.len().to_string().into_bytes(),
                    );
                    obj.body = build_dict(&entries);
                    *payload = best;
                    changed = true;
                }
            }
            FormFilter::Flate if (payload.len() as u64) <= MAX_STREAM_BYTES => {
                if let Some(raw) = inflate_zlib(payload, MAX_STREAM_BYTES)
                    && let Some(best) = deflate_zlib_best(&raw)
                    && best.len() < payload.len()
                {
                    set_dict_entry(
                        &mut entries,
                        b"/Length",
                        best.len().to_string().into_bytes(),
                    );
                    obj.body = build_dict(&entries);
                    *payload = best;
                    changed = true;
                }
            }
            _ => {}
        }
    }

    // 2. Compact insignificant whitespace in object bodies and trailer.
    for obj in &mut doc.objs {
        let compacted = compact_pdf_tokens(&obj.body);
        if compacted != obj.body {
            obj.body = compacted;
            changed = true;
        }
    }
    let compacted_trailer = compact_pdf_tokens(&doc.trailer_dict);
    if compacted_trailer != doc.trailer_dict {
        doc.trailer_dict = compacted_trailer;
        changed = true;
    }

    // 3. Iteratively deduplicate equivalent non-structural objects (both streams and dicts).
    if dedup_objects(doc, true) {
        changed = true;
    }

    // 4. Drop unreferenced objects and renumber remaining objects densely 1..=N.
    if gc_and_renumber(doc) {
        changed = true;
    }

    changed
}

fn dedup_objects(doc: &mut ParsedPdf, include_non_streams: bool) -> bool {
    let mut any_changed = false;
    let mut trailer_roots = HashSet::new();
    collect_refs(&doc.trailer_dict, &mut trailer_roots);

    for _ in 0..MAX_DEDUP_PASSES {
        let mut order: Vec<usize> = (0..doc.objs.len()).collect();
        order.sort_unstable_by_key(|&i| doc.objs[i].id);

        let mut seen: HashMap<(Vec<u8>, Option<&[u8]>), usize> = HashMap::new();
        let mut remap: HashMap<usize, usize> = HashMap::new();

        for &i in &order {
            let obj = &doc.objs[i];
            if trailer_roots.contains(&obj.id) {
                continue;
            }
            if !include_non_streams && obj.stream.is_none() {
                continue;
            }
            if is_structural_pdf_object(&obj.body) {
                continue;
            }
            let key_body = if include_non_streams {
                canonicalize_pdf_value(&obj.body, 0)
            } else {
                obj.body.clone()
            };
            let key = (key_body, obj.stream.as_deref());
            match seen.entry(key) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(obj.id);
                }
                std::collections::hash_map::Entry::Occupied(o) => {
                    remap.insert(obj.id, *o.get());
                }
            }
        }
        if remap.is_empty() {
            break;
        }
        any_changed = true;
        doc.objs.retain(|obj| !remap.contains_key(&obj.id));
        for obj in &mut doc.objs {
            obj.body = apply_remap(&obj.body, &remap);
        }
        doc.trailer_dict = apply_remap(&doc.trailer_dict, &remap);
    }
    any_changed
}

fn gc_and_renumber(doc: &mut ParsedPdf) -> bool {
    let by_id: HashMap<usize, usize> = doc
        .objs
        .iter()
        .enumerate()
        .map(|(idx, obj)| (obj.id, idx))
        .collect();

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut seeds = HashSet::new();
    collect_refs(&doc.trailer_dict, &mut seeds);
    for id in seeds {
        if visited.insert(id) {
            queue.push_back(id);
        }
    }
    while let Some(id) = queue.pop_front() {
        let Some(&idx) = by_id.get(&id) else {
            continue;
        };
        let mut refs = HashSet::new();
        collect_refs(&doc.objs[idx].body, &mut refs);
        for target in refs {
            if visited.insert(target) {
                queue.push_back(target);
            }
        }
    }

    let before_len = doc.objs.len();
    let before_count = doc.count;
    doc.objs.retain(|obj| visited.contains(&obj.id));
    doc.objs.sort_unstable_by_key(|obj| obj.id);

    let new_count = doc.objs.len() + 1;
    let needs_remap = doc.objs.iter().enumerate().any(|(i, obj)| obj.id != i + 1);
    if !needs_remap && doc.objs.len() == before_len && new_count == before_count {
        return false;
    }

    let mut remap = HashMap::new();
    for (i, obj) in doc.objs.iter_mut().enumerate() {
        let new_id = i + 1;
        if obj.id != new_id {
            remap.insert(obj.id, new_id);
            obj.id = new_id;
        }
    }
    if !remap.is_empty() {
        for obj in &mut doc.objs {
            obj.body = apply_remap(&obj.body, &remap);
        }
        doc.trailer_dict = apply_remap(&doc.trailer_dict, &remap);
    }
    if let Some(mut entries) = parse_dict_entries(&doc.trailer_dict) {
        set_dict_entry(&mut entries, b"/Size", new_count.to_string().into_bytes());
        doc.trailer_dict = build_dict(&entries);
        doc.count = new_count;
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Share mode: selective photographic downscaling + optimized baseline JPEG q86 (4:2:0)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageColorSpace {
    DeviceRgb,
    DeviceGray,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageFilter {
    None,
    Flate,
    Dct,
    Other,
}

struct ImageInfoDict {
    width: u32,
    height: u32,
    bits_per_component: u32,
    color_space: ImageColorSpace,
    filter: ImageFilter,
    has_smask_or_mask: bool,
    is_image_mask: bool,
    has_decode_or_parms: bool,
    smask_ref: Option<usize>,
    mask_ref: Option<usize>,
}

fn parse_direct_u32(val: Option<&[u8]>) -> Option<u32> {
    let v = val?.trim_ascii();
    if parse_indirect_ref(v, 0).is_some() {
        return None;
    }
    std::str::from_utf8(v).ok()?.parse().ok()
}

fn inspect_image_entries(entries: &[(Vec<u8>, Vec<u8>)]) -> Option<ImageInfoDict> {
    if find_dict_entry(entries, b"/Subtype") != Some(b"/Image") {
        return None;
    }
    let width = parse_direct_u32(find_dict_entry(entries, b"/Width"))?;
    let height = parse_direct_u32(find_dict_entry(entries, b"/Height"))?;
    if width == 0 || height == 0 {
        return None;
    }
    let is_image_mask = find_dict_entry(entries, b"/ImageMask") == Some(b"true");
    let bits_per_component = parse_direct_u32(find_dict_entry(entries, b"/BitsPerComponent"))
        .unwrap_or(if is_image_mask { 1 } else { 0 });
    let color_space = match find_dict_entry(entries, b"/ColorSpace").map(str_trim_bytes) {
        Some(b"/DeviceRGB") => ImageColorSpace::DeviceRgb,
        Some(b"/DeviceGray") => ImageColorSpace::DeviceGray,
        _ => ImageColorSpace::Other,
    };
    let filter = match find_dict_entry(entries, b"/Filter").map(str_trim_bytes) {
        None => ImageFilter::None,
        Some(b"/FlateDecode") => ImageFilter::Flate,
        Some(b"/DCTDecode") => ImageFilter::Dct,
        Some(v) if v.starts_with(b"[") && v.ends_with(b"]") => {
            match str_trim_bytes(&v[1..v.len() - 1]) {
                b"/FlateDecode" => ImageFilter::Flate,
                b"/DCTDecode" => ImageFilter::Dct,
                _ => ImageFilter::Other,
            }
        }
        Some(_) => ImageFilter::Other,
    };
    let smask_val = find_dict_entry(entries, b"/SMask");
    let mask_val = find_dict_entry(entries, b"/Mask");
    let smask_ref = smask_val.and_then(|v| parse_indirect_ref(v.trim_ascii(), 0).map(|(id, _)| id));
    let mask_ref = mask_val.and_then(|v| parse_indirect_ref(v.trim_ascii(), 0).map(|(id, _)| id));
    let has_smask_or_mask = smask_val.is_some() || mask_val.is_some();
    let has_decode_or_parms = find_dict_entry(entries, b"/Decode").is_some()
        || find_dict_entry(entries, b"/DecodeParms").is_some();
    Some(ImageInfoDict {
        width,
        height,
        bits_per_component,
        color_space,
        filter,
        has_smask_or_mask,
        is_image_mask,
        has_decode_or_parms,
        smask_ref,
        mask_ref,
    })
}

/// Orientation-aware fit into `2880×1620` (75% of 4K) that preserves aspect ratio and never upscales.
pub(crate) fn share_target_size(w: u32, h: u32) -> (u32, u32) {
    let (max_w, max_h) = if w >= h {
        (SHARE_MAX_LONG_EDGE, SHARE_MAX_SHORT_EDGE)
    } else {
        (SHARE_MAX_SHORT_EDGE, SHARE_MAX_LONG_EDGE)
    };
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
    (
        (f64::from(w) * scale).round().max(1.0) as u32,
        (f64::from(h) * scale).round().max(1.0) as u32,
    )
}

/// Returns `true` when decoded 8-bit RGB pixels look like a QR code, line art, floor plan, logo,
/// or flat UI graphic rather than a continuous-tone photograph.
pub(crate) fn is_non_photo_rgb(rgb: &[u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    let total_px = w.saturating_mul(h);
    if total_px == 0 || rgb.len() < total_px * 3 {
        return true;
    }
    // Sample up to ~65,536 pixels on a uniform deterministic grid, always checking the immediate
    // horizontal neighbor (x + 1) to measure true flat-run adjacency without stride inflation.
    let target_samples = 65_536usize;
    let stride = ((total_px as f64 / target_samples as f64).sqrt().floor() as usize).max(1);

    let mut buckets: HashMap<u16, u32> = HashMap::with_capacity(512);
    let mut sampled: u64 = 0;
    let mut exact_flat_pairs: u64 = 0;
    let mut total_pairs: u64 = 0;
    let mut extreme_luma: u64 = 0;
    let mut near_neutral: u64 = 0;

    let mut y = 0usize;
    while y < h {
        let row = y * w * 3;
        let mut x = 0usize;
        while x < w {
            let idx = row + x * 3;
            let (r, g, b) = (rgb[idx], rgb[idx + 1], rgb[idx + 2]);
            let key = ((u16::from(r >> 3)) << 10) | ((u16::from(g >> 3)) << 5) | u16::from(b >> 3);
            *buckets.entry(key).or_insert(0) += 1;
            sampled += 1;

            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c - min_c <= 16 {
                near_neutral += 1;
            }
            let luma = (u32::from(r) * 54 + u32::from(g) * 183 + u32::from(b) * 19) >> 8;
            if luma <= 24 || luma >= 231 {
                extreme_luma += 1;
            }
            if x + 1 < w {
                let n = idx + 3;
                total_pairs += 1;
                if rgb[n] == r && rgb[n + 1] == g && rgb[n + 2] == b {
                    exact_flat_pairs += 1;
                }
            }
            x += stride;
        }
        y += stride;
    }
    if sampled == 0 {
        return true;
    }

    // 1. Low 5-bit color palette (QR codes, logos, flat diagrams, crisp floor plans).
    if buckets.len() <= 48 {
        return true;
    }

    // 2. Dominant top-2 or top-8 colors (QR codes incl. colored/anti-aliased, line art, wireframes).
    let mut counts: Vec<u32> = buckets.into_values().collect();
    counts.sort_unstable_by(|a, b| b.cmp(a));
    let top2: u64 = counts.iter().take(2).map(|&c| u64::from(c)).sum();
    let top8: u64 = counts.iter().take(8).map(|&c| u64::from(c)).sum();
    if top2 * 100 >= sampled * 85 || top8 * 100 >= sampled * 93 {
        return true;
    }

    // 3. Bilevel near-neutral monochrome (catches scaled/ringed QR codes and scanned line art).
    if extreme_luma * 100 >= sampled * 90 && near_neutral * 100 >= sampled * 90 {
        return true;
    }

    // 4. High exact-flat horizontal adjacency (UI screenshots, slides, CAD drawings, charts).
    //    Rich-palette studio renders with a large solid backdrop keep the higher 90% threshold.
    let unique_buckets = counts.len();
    if total_pairs > 0
        && ((exact_flat_pairs * 100 >= total_pairs * 72 && unique_buckets <= 256)
            || exact_flat_pairs * 100 >= total_pairs * 90)
    {
        return true;
    }

    false
}

/// Returns `true` when an 8-bit grayscale mask is a smooth continuous-tone blur (such as a soft
/// `box-shadow` mask) rather than a crisp/bilevel mask.
fn is_smooth_gray_mask(gray: &[u8]) -> bool {
    let mut seen = [false; 256];
    let mut unique = 0usize;
    let step = (gray.len() / 32_768).max(1);
    for &v in gray.iter().step_by(step) {
        if !seen[v as usize] {
            seen[v as usize] = true;
            unique += 1;
            if unique >= 48 {
                return true;
            }
        }
    }
    false
}

fn encode_baseline_jpeg_rgb(rgb: &[u8], width: u32, height: u32, quality: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if rgb.len() != w.checked_mul(h)?.checked_mul(3)? {
        return None;
    }
    let mut rgba = vec![255u8; w.checked_mul(h)?.checked_mul(4)?];
    for (src, dst) in rgb.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
    }
    let info = ImageInfo::new(
        (width as i32, height as i32),
        ColorType::RGBA8888,
        AlphaType::Opaque,
        None,
    );
    let pixmap = Pixmap::new(&info, &mut rgba, w * 4)?;
    let opts = jpeg_encoder::Options {
        quality,
        downsample: Downsample::BothDirections, // 4:2:0
        alpha_option: AlphaOption::Ignore,
        ..Default::default()
    };
    jpeg_encoder::encode_pixmap(&pixmap, &opts).map(|data| data.as_bytes().to_vec())
}

fn encode_baseline_jpeg_gray(
    gray: &[u8],
    width: u32,
    height: u32,
    quality: u32,
) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if gray.len() != w.checked_mul(h)? {
        return None;
    }
    let mut buf = gray.to_vec();
    let info = ImageInfo::new(
        (width as i32, height as i32),
        ColorType::Gray8,
        AlphaType::Opaque,
        None,
    );
    let pixmap = Pixmap::new(&info, &mut buf, w)?;
    let opts = jpeg_encoder::Options {
        quality,
        downsample: Downsample::BothDirections,
        alpha_option: AlphaOption::Ignore,
        ..Default::default()
    };
    jpeg_encoder::encode_pixmap(&pixmap, &opts).map(|data| data.as_bytes().to_vec())
}

/// Losslessly re-encodes a raw 8-bit RGB image using PDF `FlateDecode` with PNG Paeth
/// prediction (`/Predictor 14`, PDF 32000-1 §7.4.4.4) when it shrinks the payload enough to beat
/// the `/DecodeParms` dictionary overhead (e.g. small smooth-gradient icons that Skia emitted as
/// unpredicted zlib when running at `encoding_quality = 101`).
fn try_png_paeth_rgb(
    entries: &mut Vec<(Vec<u8>, Vec<u8>)>,
    body: &mut Vec<u8>,
    payload: &mut Vec<u8>,
    raw_rgb: &[u8],
    width: u32,
    height: u32,
) {
    let (w, h) = (width as usize, height as usize);
    let Some(row_bytes) = w.checked_mul(3) else {
        return;
    };
    let Some(expected) = row_bytes.checked_mul(h) else {
        return;
    };
    if raw_rgb.len() != expected || expected == 0 {
        return;
    }
    let mut filtered = Vec::with_capacity(expected + h);
    for y in 0..h {
        let cur = &raw_rgb[y * row_bytes..(y + 1) * row_bytes];
        let prev = if y > 0 {
            Some(&raw_rgb[(y - 1) * row_bytes..y * row_bytes])
        } else {
            None
        };
        filtered.push(4); // PNG Paeth filter tag
        for x in 0..row_bytes {
            let a = if x >= 3 { cur[x - 3] } else { 0 };
            let b = prev.map_or(0, |p| p[x]);
            let c = if x >= 3 {
                prev.map_or(0, |p| p[x - 3])
            } else {
                0
            };
            let p = i32::from(a) + i32::from(b) - i32::from(c);
            let pa = (p - i32::from(a)).abs();
            let pb = (p - i32::from(b)).abs();
            let pc = (p - i32::from(c)).abs();
            let pr = if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            };
            filtered.push(cur[x].wrapping_sub(pr));
        }
    }
    let Some(encoded) = deflate_zlib_best(&filtered) else {
        return;
    };
    let parms = format!("<</Predictor 14/Colors 3/BitsPerComponent 8/Columns {width}>>");
    let overhead = b"/DecodeParms".len() + parms.len() + 8;
    if encoded.len() + overhead >= payload.len() {
        return;
    }
    set_dict_entry(entries, b"/Filter", b"/FlateDecode".to_vec());
    set_dict_entry(entries, b"/DecodeParms", parms.into_bytes());
    set_dict_entry(entries, b"/Length", encoded.len().to_string().into_bytes());
    *body = build_dict(entries);
    *payload = encoded;
}

fn share_optimize_images(doc: &mut ParsedPdf, from_skia_lossless: bool) -> OptimizeStats {
    let mut stats = OptimizeStats::default();
    // Identify every object referenced as an image mask (/SMask or /Mask) or inside an
    // ExtGState /SMask Form XObject so masks and transparency are never treated as photos.
    let mut image_mask_ids = HashSet::new();
    let mut extgstate_smask_forms = HashSet::new();
    for obj in &doc.objs {
        collect_smask_form_ids(&obj.body, &mut extgstate_smask_forms);
        if let Some(entries) = parse_dict_entries(&obj.body)
            && let Some(info) = inspect_image_entries(&entries)
        {
            if let Some(id) = info.smask_ref {
                image_mask_ids.insert(id);
            }
            if let Some(id) = info.mask_ref {
                image_mask_ids.insert(id);
            }
        }
    }

    let mut extgstate_smask_refs = HashSet::new();
    let mut non_smask_refs = HashSet::new();
    for obj in &doc.objs {
        if extgstate_smask_forms.contains(&obj.id) {
            collect_refs(&obj.body, &mut extgstate_smask_refs);
        } else {
            collect_refs(&obj.body, &mut non_smask_refs);
        }
    }
    collect_refs(&doc.trailer_dict, &mut non_smask_refs);

    for obj in &mut doc.objs {
        let Some(payload) = obj.stream.as_mut() else {
            continue;
        };
        let Some(mut entries) = parse_dict_entries(&obj.body) else {
            continue;
        };
        let Some(info) = inspect_image_entries(&entries) else {
            continue;
        };
        if info.bits_per_component != 8
            || info.is_image_mask
            || info.has_smask_or_mask
            || info.has_decode_or_parms
            || image_mask_ids.contains(&obj.id)
        {
            continue;
        }
        let pixels = u64::from(info.width) * u64::from(info.height);

        // Preserve Skia's own q90 baseline grayscale encoding for smooth box-shadow blur masks
        // emitted as FlateDecode when Share runs Skia at encoding_quality = 101, avoiding ~10x
        // shadow bloat without changing resolution or touching sharp/bilevel/image masks.
        if from_skia_lossless
            && info.color_space == ImageColorSpace::DeviceGray
            && info.filter == ImageFilter::Flate
            && extgstate_smask_refs.contains(&obj.id)
            && !non_smask_refs.contains(&obj.id)
            && pixels >= MASK_MIN_PIXELS
            && pixels <= MAX_STREAM_BYTES
            && payload.len() >= MASK_MIN_BYTES
        {
            if let Some(gray) = inflate_zlib(payload, pixels)
                && gray.len() as u64 == pixels
                && is_smooth_gray_mask(&gray)
                && let Some(jpeg) = encode_baseline_jpeg_gray(
                    &gray,
                    info.width,
                    info.height,
                    SHARE_BLUR_MASK_JPEG_QUALITY,
                )
                && jpeg.len() < payload.len()
            {
                set_dict_entry(&mut entries, b"/Filter", b"/DCTDecode".to_vec());
                remove_dict_entry(&mut entries, b"/ColorTransform");
                set_dict_entry(
                    &mut entries,
                    b"/Length",
                    jpeg.len().to_string().into_bytes(),
                );
                obj.body = build_dict(&entries);
                *payload = jpeg;
            }
            continue;
        }

        if info.color_space != ImageColorSpace::DeviceRgb || extgstate_smask_refs.contains(&obj.id)
        {
            continue;
        }
        let Some(expected_rgb) = pixels.checked_mul(3) else {
            continue;
        };
        if expected_rgb > MAX_STREAM_BYTES {
            continue;
        }

        let too_small_for_jpeg = info.width < SHARE_MIN_EDGE
            || info.height < SHARE_MIN_EDGE
            || pixels < SHARE_MIN_PIXELS
            || payload.len() < SHARE_MIN_BYTES;
        if too_small_for_jpeg {
            if from_skia_lossless
                && info.filter == ImageFilter::Flate
                && payload.len() >= 4096
                && let Some(raw) = inflate_zlib(payload, expected_rgb)
            {
                try_png_paeth_rgb(
                    &mut entries,
                    &mut obj.body,
                    payload,
                    &raw,
                    info.width,
                    info.height,
                );
            }
            if from_skia_lossless && info.filter == ImageFilter::Flate {
                stats.kept_skia_flate_rgb_bytes += payload.len() as u64;
            }
            continue;
        }

        let (target_w, target_h) = share_target_size(info.width, info.height);
        let resized = target_w != info.width || target_h != info.height;

        let was_dct = info.filter == ImageFilter::Dct;
        if was_dct && !resized {
            let bpp = payload.len() as f64 / pixels as f64;
            if bpp <= SHARE_ALREADY_EFFICIENT_BPP {
                continue;
            }
        }

        let rgb_bytes: Vec<u8> = match info.filter {
            ImageFilter::None => {
                if payload.len() as u64 != expected_rgb {
                    continue;
                }
                payload.clone()
            }
            ImageFilter::Flate => {
                let Some(raw) = inflate_zlib(payload, expected_rgb) else {
                    continue;
                };
                if raw.len() as u64 != expected_rgb {
                    continue;
                }
                raw
            }
            ImageFilter::Dct => {
                let Ok(decoded) =
                    image::load_from_memory_with_format(payload, image::ImageFormat::Jpeg)
                else {
                    continue;
                };
                if decoded.width() != info.width || decoded.height() != info.height {
                    continue;
                }
                decoded.into_rgb8().into_raw()
            }
            ImageFilter::Other => continue,
        };

        if is_non_photo_rgb(&rgb_bytes, info.width, info.height) {
            if from_skia_lossless && info.filter == ImageFilter::Flate && payload.len() >= 4096 {
                try_png_paeth_rgb(
                    &mut entries,
                    &mut obj.body,
                    payload,
                    &rgb_bytes,
                    info.width,
                    info.height,
                );
            }
            if from_skia_lossless && info.filter == ImageFilter::Flate {
                stats.kept_skia_flate_rgb_bytes += payload.len() as u64;
            }
            continue;
        }

        let final_rgb = if resized {
            let Some(img) = image::RgbImage::from_raw(info.width, info.height, rgb_bytes) else {
                continue;
            };
            image::imageops::resize(&img, target_w, target_h, FilterType::Lanczos3).into_raw()
        } else {
            rgb_bytes
        };

        let Some(jpeg) =
            encode_baseline_jpeg_rgb(&final_rgb, target_w, target_h, SHARE_JPEG_QUALITY)
        else {
            continue;
        };

        // Keep the original if optimization doesn't win (and require >= 5% reduction before
        // accepting a second lossy pass on a non-resized JPEG).
        let keep = if was_dct && !resized {
            jpeg.len() <= (payload.len() * 95) / 100
        } else {
            jpeg.len() < payload.len()
        };
        if !keep {
            if from_skia_lossless && info.filter == ImageFilter::Flate {
                stats.kept_skia_flate_rgb_bytes += payload.len() as u64;
            }
            continue;
        }
        if resized {
            stats.resized_photo_pixels = stats.resized_photo_pixels.saturating_add(pixels);
        }

        set_dict_entry(&mut entries, b"/Width", target_w.to_string().into_bytes());
        set_dict_entry(&mut entries, b"/Height", target_h.to_string().into_bytes());
        set_dict_entry(&mut entries, b"/Filter", b"/DCTDecode".to_vec());
        // Omit /ColorTransform so PDF 32000-1 §7.4.8 default (1, YCbCr -> RGB) applies cleanly
        // alongside Skia's standard JFIF 4:2:0 output.
        remove_dict_entry(&mut entries, b"/ColorTransform");
        set_dict_entry(
            &mut entries,
            b"/Length",
            jpeg.len().to_string().into_bytes(),
        );
        obj.body = build_dict(&entries);
        *payload = jpeg;
    }
    stats
}
