//! HTML artboard discovery, natural ordering and lightweight source analysis.
//!
//! Everything here is dependency-free scanning (no DOM parser): it only needs to find titles,
//! viewport hints and the local files an artboard pulls in, which a tolerant tag/CSS scanner
//! does reliably and cheaply enough to run on every save.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::WatchError;

/// Viewport used when an artboard carries no size hint (16:9 Full HD slide).
pub const DEFAULT_VIEWPORT: [u32; 2] = [1920, 1080];

/// Maximum path depth (in components, file name included) below the workspace root that is
/// searched for artboards: `a.html` is depth 1, `x/y/a.html` is depth 3.
pub const MAX_DEPTH: usize = 3;

/// Directory names that are never searched for artboards (hidden directories are skipped too).
const IGNORED_DIRS: &[&str] = &["node_modules", "target", ".canvas-data", ".git"];

/// How deep `@import` / `url()` chains inside stylesheets are followed.
const MAX_CSS_DEPTH: usize = 4;

/// Largest accepted viewport edge; anything bigger is treated as a bogus hint.
const MAX_VIEWPORT_EDGE: u32 = 32_768;

/// An `.html` / `.htm` artboard found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredArtboard {
    /// Absolute path of the source file.
    pub path: PathBuf,
    /// Path relative to the discovery root, `/`-separated (e.g. `appendix/01-intro.html`).
    pub rel_path: String,
    /// `<title>` text (entities decoded, whitespace collapsed) or the file stem.
    pub title: String,
    /// Design viewport `[width, height]` in CSS px.
    pub viewport: [u32; 2],
    /// Lowercase hex SHA-256 of the file bytes.
    pub revision: String,
    /// 1-based position in natural `rel_path` order.
    pub order: u32,
}

/// Lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Recursively discovers artboards under `dir` (up to [`MAX_DEPTH`], skipping hidden
/// directories, `node_modules`, `target` and `.canvas-data`) and returns them in natural
/// `rel_path` order with `order` numbered from 1.
///
/// Files that vanish or cannot be read mid-scan are skipped with a warning; an unreadable or
/// missing `dir` is an error.
pub fn discover_artboards(dir: &Path) -> Result<Vec<DiscoveredArtboard>, WatchError> {
    let root = absolute_normalized(dir);
    let meta = fs::metadata(&root).map_err(|source| WatchError::Io {
        path: root.clone(),
        source,
    })?;
    if !meta.is_dir() {
        return Err(WatchError::NotADirectory(root));
    }
    let mut boards = Vec::new();
    for path in collect_html_files(&root)? {
        match fs::read(&path) {
            Ok(bytes) => {
                let revision = sha256_hex(&bytes);
                boards.push(analyze_artboard(&root, &path, &bytes, revision).artboard);
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "skipping unreadable artboard")
            }
        }
    }
    sort_and_number(&mut boards);
    Ok(boards)
}

/// Local files referenced by an HTML document, resolved against `html_path`'s directory.
///
/// Covers `<link href>`, `<img src/srcset>`, `<source>`, `<video poster>`, SVG
/// `<image>/<use href>`, `<iframe>/<embed src>`, `<object data>`, `url(...)` in `<style>` blocks
/// and `style="..."` attributes, and `@import` rules. Remote URLs (`http:`, `data:`, `//cdn`,
/// fragments, ...) are dropped, `?query`/`#fragment` suffixes stripped, `%xx` escapes decoded,
/// and `.`/`..` segments normalized lexically. `file://` URLs and absolute paths are kept.
/// Results are de-duplicated in document order; files are not checked for existence.
pub fn extract_linked_assets(html_path: &Path, html: &str) -> Vec<PathBuf> {
    let tags = scan_tags(html);
    let mut assets = linked_assets_from_tags(&base_dir(html_path), &tags);
    let own = normalize_path(html_path);
    assets.retain(|p| *p != own);
    assets
}

/// Local files referenced by a stylesheet (`@import "x.css"`, `@import url(x.css)`, and every
/// `url(...)` such as fonts and background images), resolved against `css_path`'s directory.
pub fn extract_css_assets(css_path: &Path, css: &str) -> Vec<PathBuf> {
    let base = base_dir(css_path);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in css_references(css) {
        if let Some(path) = resolve_local_ref(&base, &raw) {
            if seen.insert(path.clone()) {
                out.push(path);
            }
        }
    }
    out
}

/// Detects an artboard file's declared viewport `[width, height]` in CSS px from
/// `<meta name="canvas-viewport">`, `<meta name="viewport">`, or `html`/`body`/`:root` CSS rules
/// (including linked stylesheets), falling back to `None` if unreadable or unspecified.
pub fn detect_viewport(path: &Path) -> Option<[u32; 2]> {
    let bytes = std::fs::read(path).ok()?;
    let html = String::from_utf8_lossy(&bytes);
    let tags = scan_tags(&html);
    let base = base_dir(path);
    let mut css_cache = CssCache::default();
    viewport_from_meta(&tags).or_else(|| viewport_from_css(&base, &tags, &mut css_cache))
}

/// Natural string ordering: ASCII digit runs compare numerically (`2 < 10`), the rest
/// case-insensitively, with exact byte order as the final tie-break so the order is total.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_cmp_with(a, b, true)
        .then_with(|| natural_cmp_with(a, b, false))
        .then_with(|| a.cmp(b))
}

/// [`natural_cmp`] applied per `/`-separated path component, so a directory's files stay
/// together (`a/2.html < a/10.html < a-b.html`).
pub fn natural_path_cmp(a: &str, b: &str) -> Ordering {
    let mut left = a.split('/');
    let mut right = b.split('/');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => match natural_cmp(x, y) {
                Ordering::Equal => {}
                other => return other,
            },
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Crate-internal helpers shared with the watcher.
// ---------------------------------------------------------------------------------------------

/// Result of analysing one artboard: its metadata plus the transitive local dependencies.
pub(crate) struct ArtboardAnalysis {
    pub artboard: DiscoveredArtboard,
    /// Direct references plus files pulled in through stylesheets, de-duplicated.
    pub deps: Vec<PathBuf>,
}

/// Analyses `bytes` (the content of `path`, whose SHA-256 is `revision`). `order` is left at 0.
pub(crate) fn analyze_artboard(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    revision: String,
) -> ArtboardAnalysis {
    let html = String::from_utf8_lossy(bytes);
    let tags = scan_tags(&html);
    let base = base_dir(path);
    let mut css_cache = CssCache::default();

    let title = title_from_tags(&tags).unwrap_or_else(|| file_stem(path));
    let viewport = viewport_from_meta(&tags)
        .or_else(|| viewport_from_css(&base, &tags, &mut css_cache))
        .unwrap_or(DEFAULT_VIEWPORT);

    let own = normalize_path(path);
    let mut deps = dependency_closure(linked_assets_from_tags(&base, &tags), &mut css_cache);
    deps.retain(|p| *p != own);

    ArtboardAnalysis {
        artboard: DiscoveredArtboard {
            path: path.to_path_buf(),
            rel_path: rel_path_string(root, path),
            title,
            viewport,
            revision,
            order: 0,
        },
        deps,
    }
}

/// Sorts by natural `rel_path` order and renumbers `order` from 1.
pub(crate) fn sort_and_number(boards: &mut [DiscoveredArtboard]) {
    boards.sort_by(|a, b| natural_path_cmp(&a.rel_path, &b.rel_path));
    for (index, board) in boards.iter_mut().enumerate() {
        board.order = u32::try_from(index + 1).unwrap_or(u32::MAX);
    }
}

/// All artboard files under `root` (unsorted).
pub(crate) fn collect_html_files(root: &Path) -> Result<Vec<PathBuf>, WatchError> {
    let mut out = Vec::new();
    walk(root, 1, &mut out).map_err(|source| WatchError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    Ok(out)
}

/// Artboard files inside `dir`, which must lie under `root`; depth is measured from `root`.
pub(crate) fn collect_html_files_under(root: &Path, dir: &Path) -> Vec<PathBuf> {
    let Ok(rel) = dir.strip_prefix(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Err(err) = walk(dir, rel.components().count() + 1, &mut out) {
        tracing::debug!(dir = %dir.display(), %err, "cannot scan directory");
    }
    out
}

/// Whether `path` (absolute, normalized) is an artboard location under `root`: `.html`/`.htm`,
/// not hidden, within [`MAX_DEPTH`], and not inside an ignored or hidden directory.
pub(crate) fn is_artboard_path(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let mut names = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(name) => match name.to_str() {
                Some(name) => names.push(name),
                None => return false,
            },
            _ => return false,
        }
    }
    let Some((file, dirs)) = names.split_last() else {
        return false;
    };
    names.len() <= MAX_DEPTH
        && is_artboard_file_name(file)
        && !dirs.iter().any(|dir| is_ignored_dir_name(dir))
}

/// Whether `path` sits inside an ignored or hidden directory below `root` (or is one).
pub(crate) fn is_in_ignored_dir(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return true;
    };
    rel.components().any(|component| match component {
        Component::Normal(name) => name.to_str().is_none_or(is_ignored_dir_name),
        _ => true,
    })
}

/// Lexically resolves `.` and `..` (no filesystem access, symlinks untouched).
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Absolute, lexically normalized form of `path` (relative paths resolve against the cwd).
pub(crate) fn absolute_normalized(path: &Path) -> PathBuf {
    normalize_path(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

pub(crate) fn is_css_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("css"))
}

/// Re-derives the dependency list and viewport of an artboard after a stylesheet changed.
pub(crate) fn reanalyze_dependencies(path: &Path, bytes: &[u8]) -> (Vec<PathBuf>, [u32; 2]) {
    let analysis = analyze_artboard(Path::new(""), path, bytes, String::new());
    (analysis.deps, analysis.artboard.viewport)
}

// ---------------------------------------------------------------------------------------------
// Directory walking.
// ---------------------------------------------------------------------------------------------

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::debug!(dir = %dir.display(), %err, "skipping unreadable entry");
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth < MAX_DEPTH && !is_ignored_dir_name(name) {
                if let Err(err) = walk(&path, depth + 1, out) {
                    tracing::debug!(dir = %path.display(), %err, "skipping unreadable directory");
                }
            }
        } else if is_artboard_file_name(name) && (file_type.is_file() || path.is_file()) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_ignored_dir_name(name: &str) -> bool {
    name.starts_with('.') || IGNORED_DIRS.contains(&name)
}

fn is_artboard_file_name(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

fn rel_path_string(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<Cow<'_, str>> = rel
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn base_dir(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Natural ordering.
// ---------------------------------------------------------------------------------------------

fn natural_cmp_with(a: &str, b: &str, fold_case: bool) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(ca), Some(cb)) = (a.chars().next(), b.chars().next()) else {
            return a.is_empty().cmp(&b.is_empty()).reverse();
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (run_a, rest_a) = split_digit_run(a);
            let (run_b, rest_b) = split_digit_run(b);
            let (num_a, num_b) = (run_a.trim_start_matches('0'), run_b.trim_start_matches('0'));
            match num_a.len().cmp(&num_b.len()).then_with(|| num_a.cmp(num_b)) {
                Ordering::Equal => {}
                other => return other,
            }
            (a, b) = (rest_a, rest_b);
        } else {
            let ord = if fold_case {
                ca.to_lowercase().cmp(cb.to_lowercase())
            } else {
                ca.cmp(&cb)
            };
            if ord != Ordering::Equal {
                return ord;
            }
            (a, b) = (&a[ca.len_utf8()..], &b[cb.len_utf8()..]);
        }
    }
}

fn split_digit_run(s: &str) -> (&str, &str) {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    s.split_at(end)
}

// ---------------------------------------------------------------------------------------------
// Tolerant HTML tag scanner.
// ---------------------------------------------------------------------------------------------

struct Tag<'a> {
    /// Lowercase tag name.
    name: String,
    /// Lowercase attribute names with raw (still entity-encoded) values.
    attrs: Vec<(String, &'a str)>,
    /// Raw text content of `<style>`, `<title>`, `<script>`, `<textarea>`.
    raw_text: Option<&'a str>,
}

impl<'a> Tag<'a> {
    fn attr(&self, name: &str) -> Option<&'a str> {
        self.attrs
            .iter()
            .find(|(attr, _)| attr == name)
            .map(|(_, value)| *value)
    }
}

/// Start tags in document order. Comments, doctype, end tags and processing instructions are
/// skipped; raw-text elements carry their content so `<` inside CSS or scripts is not misread.
fn scan_tags(html: &str) -> Vec<Tag<'_>> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut tags = Vec::new();
    let mut i = 0;
    while let Some(offset) = bytes[i..].iter().position(|&b| b == b'<') {
        let lt = i + offset;
        let rest = &bytes[lt + 1..];
        if rest.starts_with(b"!--") {
            i = find_bytes(bytes, lt + 4, b"-->").map_or(len, |p| p + 3);
            continue;
        }
        match rest.first() {
            Some(c) if c.is_ascii_alphabetic() => {}
            Some(b'/' | b'!' | b'?') => {
                i = find_byte(bytes, lt + 1, b'>').map_or(len, |p| p + 1);
                continue;
            }
            _ => {
                i = lt + 1;
                continue;
            }
        }

        let name_start = lt + 1;
        let mut j = name_start;
        while j < len && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' {
            j += 1;
        }
        let name = html[name_start..j].to_ascii_lowercase();

        let mut attrs = Vec::new();
        loop {
            while j < len && (bytes[j].is_ascii_whitespace() || bytes[j] == b'/') {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            let attr_start = j;
            while j < len
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            if j == attr_start {
                // Stray `=`: step over it so the scan always advances.
                j += 1;
                continue;
            }
            let attr_name = html[attr_start..j].to_ascii_lowercase();
            let mut k = j;
            while k < len && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            let mut value = "";
            if k < len && bytes[k] == b'=' {
                k += 1;
                while k < len && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < len && (bytes[k] == b'"' || bytes[k] == b'\'') {
                    let quote = bytes[k];
                    let value_start = k + 1;
                    let value_end = find_byte(bytes, value_start, quote).unwrap_or(len);
                    value = &html[value_start..value_end];
                    j = (value_end + 1).min(len);
                } else {
                    let value_start = k;
                    while k < len && !bytes[k].is_ascii_whitespace() && bytes[k] != b'>' {
                        k += 1;
                    }
                    value = &html[value_start..k];
                    j = k;
                }
            }
            attrs.push((attr_name, value));
        }

        let mut raw_text = None;
        if matches!(name.as_str(), "style" | "title" | "script" | "textarea") {
            let close = find_ascii_ci(bytes, j, format!("</{name}").as_bytes());
            raw_text = Some(&html[j..close.unwrap_or(len)]);
            i = close.map_or(len, |c| find_byte(bytes, c, b'>').map_or(len, |p| p + 1));
        } else {
            i = j;
        }
        tags.push(Tag {
            name,
            attrs,
            raw_text,
        });
        if i >= len {
            break;
        }
    }
    tags
}

fn find_byte(hay: &[u8], from: usize, needle: u8) -> Option<usize> {
    hay.get(from..)?
        .iter()
        .position(|&b| b == needle)
        .map(|p| p + from)
}

fn find_bytes(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|p| p + from)
}

fn find_ascii_ci(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
        .map(|p| p + from)
}

fn title_from_tags(tags: &[Tag<'_>]) -> Option<String> {
    let raw = tags.iter().find(|tag| tag.name == "title")?.raw_text?;
    let title = decode_entities(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then_some(title)
}

/// Decodes numeric references and the named entities that show up in titles and URLs.
fn decode_entities(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after
            .find(';')
            .filter(|&semi| semi <= 32)
            .and_then(|semi| decode_entity(&after[..semi]).map(|c| (c, semi)));
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn decode_entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "middot" => '·',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "laquo" => '«',
        "raquo" => '»',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "times" => '×',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "rarr" => '→',
        "larr" => '←',
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Viewport hints.
// ---------------------------------------------------------------------------------------------

/// `<meta name="canvas-viewport" content="1920x1080">`, falling back to a numeric
/// `<meta name="viewport" content="width=1920, height=1080">`.
fn viewport_from_meta(tags: &[Tag<'_>]) -> Option<[u32; 2]> {
    let metas = || tags.iter().filter(|tag| tag.name == "meta");
    let named = |wanted: &'static str| {
        metas().filter(move |tag| {
            tag.attr("name")
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(wanted))
        })
    };
    if let Some(size) = named("canvas-viewport")
        .filter_map(|tag| tag.attr("content"))
        .find_map(|content| parse_size(&decode_entities(content)))
    {
        return Some(size);
    }
    named("viewport")
        .filter_map(|tag| tag.attr("content"))
        .find_map(|content| parse_viewport_meta(&decode_entities(content)))
}

/// `1920x1080`, `1920×1080`, `1920 x 1080`, `1920,1080`, `1920px x 1080px`.
fn parse_size(s: &str) -> Option<[u32; 2]> {
    let mut parts = s.split(['x', 'X', '×', ',', '*']);
    let width = parse_px_number(parts.next()?)?;
    let height = parse_px_number(parts.next()?)?;
    parts.next().is_none().then_some([width, height])
}

fn parse_viewport_meta(s: &str) -> Option<[u32; 2]> {
    let (mut width, mut height) = (None, None);
    for pair in s.split([',', ';']) {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "width" => width = parse_px_number(value),
            "height" => height = parse_px_number(value),
            _ => {}
        }
    }
    Some([width?, height?])
}

fn parse_px_number(s: &str) -> Option<u32> {
    let s = s.trim();
    let s = s.strip_suffix("px").unwrap_or(s).trim();
    let value: f64 = s.parse().ok()?;
    if !value.is_finite() || value < 1.0 || value > f64::from(MAX_VIEWPORT_EDGE) {
        return None;
    }
    Some(value.round() as u32)
}

/// `html` / `body` / `:root` `width` + `height` in px from linked stylesheets and `<style>`
/// blocks, applied in document order so later rules win.
fn viewport_from_css(base: &Path, tags: &[Tag<'_>], cache: &mut CssCache) -> Option<[u32; 2]> {
    let (mut width, mut height) = (None, None);
    let mut apply = |css: &str| {
        let (w, h) = root_size_in_css(css);
        width = w.or(width);
        height = h.or(height);
    };
    for tag in tags {
        match tag.name.as_str() {
            "link" if is_stylesheet_link(tag) => {
                let Some(path) = tag
                    .attr("href")
                    .and_then(|href| resolve_local_ref(base, href))
                else {
                    continue;
                };
                if let Some(css) = cache.get(&path) {
                    apply(css);
                }
            }
            "style" => apply(tag.raw_text.unwrap_or_default()),
            _ => {}
        }
    }
    Some([width?, height?])
}

fn is_stylesheet_link(tag: &Tag<'_>) -> bool {
    let rel_says_stylesheet = tag.attr("rel").is_some_and(|rel| {
        rel.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("stylesheet"))
    });
    rel_says_stylesheet || tag.attr("href").is_some_and(|href| is_css_href(href))
}

fn is_css_href(href: &str) -> bool {
    let path = href.split(['?', '#']).next().unwrap_or_default();
    path.len() > 4 && path[path.len() - 4..].eq_ignore_ascii_case(".css")
}

fn root_size_in_css(css: &str) -> (Option<u32>, Option<u32>) {
    let css = strip_css_comments(css);
    let (mut width, mut height) = (None, None);
    for (selector, body) in top_level_rules(&css) {
        let targets_root = selector.split(',').any(|sel| {
            let sel = sel.trim();
            sel.eq_ignore_ascii_case("html")
                || sel.eq_ignore_ascii_case("body")
                || sel.eq_ignore_ascii_case(":root")
        });
        if !targets_root {
            continue;
        }
        for declaration in body.split(';') {
            let Some((property, value)) = declaration.split_once(':') else {
                continue;
            };
            let value = value.trim();
            let value = value.strip_suffix("!important").unwrap_or(value).trim();
            if !value.to_ascii_lowercase().ends_with("px") {
                continue;
            }
            match property.trim().to_ascii_lowercase().as_str() {
                "width" => width = parse_px_number(value).or(width),
                "height" => height = parse_px_number(value).or(height),
                _ => {}
            }
        }
    }
    (width, height)
}

/// `(selector, declarations)` for every top-level style rule. At-rule blocks (`@media`,
/// `@font-face`, ...) and statements (`@import ...;`) are skipped.
fn top_level_rules(css: &str) -> Vec<(&str, &str)> {
    let bytes = css.as_bytes();
    let mut rules = Vec::new();
    let mut prelude_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_css_string(bytes, i),
            b';' => {
                prelude_start = i + 1;
                i += 1;
            }
            b'{' => {
                let body_end = matching_brace(bytes, i);
                let prelude = css[prelude_start..i].trim();
                if !prelude.starts_with('@') {
                    rules.push((prelude, &css[i + 1..body_end.min(bytes.len())]));
                }
                i = body_end + 1;
                prelude_start = i;
            }
            b'}' => {
                // Unbalanced close brace: resynchronise after it.
                i += 1;
                prelude_start = i;
            }
            _ => i += 1,
        }
    }
    rules
}

/// Index of the `}` matching the `{` at `open` (or `bytes.len()` if unterminated).
fn matching_brace(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_css_string(bytes, i);
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Index just past the CSS string starting at `start` (honours backslash escapes).
fn skip_css_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return i + 1,
            b'\n' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn strip_css_comments(css: &str) -> Cow<'_, str> {
    if !css.contains("/*") {
        return Cow::Borrowed(css);
    }
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        out.push(' ');
        rest = match rest[start + 2..].find("*/") {
            Some(end) => &rest[start + 2 + end + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    Cow::Owned(out)
}

// ---------------------------------------------------------------------------------------------
// Asset references.
// ---------------------------------------------------------------------------------------------

/// Attribute names that load a sub-resource, per tag.
fn resource_attrs(tag: &str) -> &'static [&'static str] {
    match tag {
        "link" => &["href"],
        "img" => &["src", "srcset"],
        "source" => &["src", "srcset"],
        "video" => &["src", "poster"],
        "audio" | "track" | "iframe" | "embed" | "input" => &["src"],
        "object" => &["data"],
        "image" | "use" | "feimage" => &["href", "xlink:href"],
        "body" | "table" | "td" | "th" => &["background"],
        _ => &[],
    }
}

fn linked_assets_from_tags(base: &Path, tags: &[Tag<'_>]) -> Vec<PathBuf> {
    let mut raw_refs: Vec<String> = Vec::new();
    for tag in tags {
        for &attr in resource_attrs(&tag.name) {
            let Some(value) = tag.attr(attr) else {
                continue;
            };
            let value = decode_entities(value);
            if attr == "srcset" {
                raw_refs.extend(
                    value
                        .split(',')
                        .filter_map(|candidate| candidate.split_whitespace().next())
                        .map(str::to_owned),
                );
            } else {
                raw_refs.push(value.into_owned());
            }
        }
        if let Some(style) = tag.attr("style") {
            raw_refs.extend(css_references(&decode_entities(style)));
        }
        if tag.name == "style" {
            raw_refs.extend(css_references(tag.raw_text.unwrap_or_default()));
        }
    }
    let mut seen = HashSet::new();
    raw_refs
        .iter()
        .filter_map(|raw| resolve_local_ref(base, raw))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// Raw `url(...)` targets and `@import "..."` strings in a stylesheet, in source order.
fn css_references(css: &str) -> Vec<String> {
    let css = strip_css_comments(css);
    let lower = css.to_ascii_lowercase();
    let bytes = css.as_bytes();
    let mut found: Vec<(usize, String)> = Vec::new();

    let mut from = 0;
    while let Some(pos) = lower[from..].find("url(") {
        let at = from + pos;
        let start = at + 4;
        from = start;
        let preceded_by_ident = at > 0
            && matches!(bytes[at - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_');
        if preceded_by_ident {
            continue;
        }
        let Some(close) = css[start..].find(')') else {
            break;
        };
        let inner = css[start..start + close].trim();
        let inner = inner.trim_matches(|c| c == '"' || c == '\'').trim();
        if !inner.is_empty() {
            found.push((at, inner.to_owned()));
        }
        from = start + close + 1;
    }

    let mut from = 0;
    while let Some(pos) = lower[from..].find("@import") {
        let at = from + pos;
        let mut i = at + "@import".len();
        from = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
            let end = skip_css_string(bytes, i);
            let inner = css[i + 1..end.saturating_sub(1).max(i + 1)].trim();
            if !inner.is_empty() {
                found.push((at, inner.to_owned()));
            }
        }
    }

    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, raw)| raw).collect()
}

/// Resolves a reference to a local filesystem path, or `None` for remote/inline/fragment refs.
fn resolve_local_ref(base: &Path, raw: &str) -> Option<PathBuf> {
    let raw = decode_entities(raw.trim());
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') || raw.starts_with("//") {
        return None;
    }
    let (is_file_url, rest) = match raw.get(..5) {
        Some(scheme) if scheme.eq_ignore_ascii_case("file:") => {
            let rest = &raw[5..];
            let rest = rest.strip_prefix("//").map_or(rest, |after| {
                // Drop an optional host (`file://localhost/x`).
                after.find('/').map_or("", |slash| &after[slash..])
            });
            (true, rest)
        }
        _ if has_url_scheme(raw) => return None,
        _ => (false, raw),
    };
    let path_part = rest.split(['?', '#']).next().unwrap_or_default();
    if path_part.is_empty() {
        return None;
    }
    let decoded = percent_decode(path_part);
    let path = Path::new(decoded.as_ref());
    if is_file_url || path.is_absolute() {
        Some(normalize_path(path))
    } else {
        Some(normalize_path(&base.join(path)))
    }
}

/// `scheme:` per RFC 3986 (letter, then letters/digits/`+`/`-`/`.`), at least two characters so
/// a Windows drive letter is not mistaken for one.
fn has_url_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else {
        return false;
    };
    let scheme = &s[..colon];
    scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn percent_decode(s: &str) -> Cow<'_, str> {
    if !s.contains('%') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// Stylesheet contents read at most once per analysis (`None` = missing / unreadable).
#[derive(Default)]
struct CssCache(HashMap<PathBuf, Option<String>>);

impl CssCache {
    fn get(&mut self, path: &Path) -> Option<&str> {
        self.0
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                fs::read(path)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            })
            .as_deref()
    }
}

/// Direct references plus everything reachable through stylesheets, breadth-first.
fn dependency_closure(direct: Vec<PathBuf>, cache: &mut CssCache) -> Vec<PathBuf> {
    let mut queue: VecDeque<(PathBuf, usize)> = direct.into_iter().map(|p| (p, 0)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while let Some((path, depth)) = queue.pop_front() {
        if !seen.insert(path.clone()) {
            continue;
        }
        if depth < MAX_CSS_DEPTH && is_css_path(&path) {
            if let Some(css) = cache.get(&path) {
                let children = extract_css_assets(&path, css);
                queue.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        out.push(path);
    }
    out
}
