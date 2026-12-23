//! Synchronous, local-only [`NetProvider`] for Blitz documents.
//!
//! Artboards are plain HTML files on disk that reference sibling stylesheets, images, SVGs and
//! fonts (`./tokens.css`, `./assets/logo.svg`, …). [`FileNetProvider`] answers every Blitz
//! sub-resource request *inside* the `fetch` call:
//!
//! - `file://` URLs are read straight from disk (percent-decoded via [`Url::to_file_path`]),
//! - `data:` URIs (base64 or percent-encoded) are decoded in memory,
//! - anything else (`http(s)://`, `ftp://`, …) fails immediately through
//!   [`NetHandler::error`], so rendering never waits on the network.
//!
//! Blitz's resource handlers push their parsed result onto the document's event channel, and
//! `BaseDocument::resolve_frame` drains that channel (`handle_messages`) before styling. Because
//! every request is answered before `fetch` returns, a single resolve applies render-blocking
//! `<link rel="stylesheet">` sheets; resources first requested *during* a resolve (CSS
//! `background-image`s) are applied by the next one. [`FileNetProvider::delivered_count`] lets the
//! owner detect that case and resolve again (see `ArtboardDoc`).
//!
//! Raster images are the exception: the provider decodes them itself, once per process, and
//! queues the pixels for the owner to hand to the document ([`FileNetProvider::take_decoded`]).
//! Blitz's own handler would decode a private copy for every document that uses the file.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use serde::{Deserialize, Serialize};
use url::{Position, Url};

/// A sub-resource request that could not be satisfied locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetFailure {
    /// The requested URL (data URIs are truncated to keep logs readable).
    pub url: String,
    /// Human-readable reason.
    pub reason: String,
}

/// A raster image decoded to RGBA8, waiting to be handed to the document that asked for it.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    /// The request URL, verbatim.
    pub url: String,
    pub width: u32,
    pub height: u32,
    /// Shared with every other live document, in any thread, that loaded the same bytes.
    pub rgba: Arc<Vec<u8>>,
}

/// Decoded pixels of an encoded image, alive for as long as any document or display list
/// still holds them.
struct SharedPixels {
    width: u32,
    height: u32,
    rgba: Weak<Vec<u8>>,
}

/// Every decoded image still in use, keyed by a hash and the length of its encoded bytes.
static DECODED_IMAGES: Mutex<Option<HashMap<(u64, usize), SharedPixels>>> = Mutex::new(None);

/// Decodes the raster image `encoded`, or returns the pixels another document already decoded
/// from the same bytes. `None` when the bytes are not a raster image this build can decode
/// (SVG, a stylesheet, a font, a broken file): Blitz's own handler takes those.
pub fn decode_image_shared(encoded: &[u8]) -> Option<(u32, u32, Arc<Vec<u8>>)> {
    image::guess_format(encoded).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    encoded.hash(&mut hasher);
    let key = (hasher.finish(), encoded.len());
    let live = |images: &HashMap<(u64, usize), SharedPixels>| {
        let shared = images.get(&key)?;
        Some((shared.width, shared.height, shared.rgba.upgrade()?))
    };
    if let Some(hit) = lock(&DECODED_IMAGES).as_ref().and_then(live) {
        return Some(hit);
    }
    // Decoded outside the lock, the same way Blitz does it.
    let decoded = image::ImageReader::new(std::io::Cursor::new(encoded))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    let rgba = Arc::new(decoded.into_rgba8().into_raw());
    let mut guard = lock(&DECODED_IMAGES);
    let images = guard.get_or_insert_with(HashMap::new);
    // Another thread may have decoded the same file meanwhile: keep one copy.
    if let Some(hit) = live(images) {
        return Some(hit);
    }
    images.retain(|_, shared| shared.rgba.strong_count() > 0);
    images.insert(
        key,
        SharedPixels {
            width,
            height,
            rgba: Arc::downgrade(&rgba),
        },
    );
    Some((width, height, rgba))
}

/// Synchronous local resource loader for Blitz (`file://` + `data:`; never touches the network).
#[derive(Debug, Default)]
pub struct FileNetProvider {
    base_url: Option<Url>,
    /// Every local file successfully read for the document (stylesheets, `@import`s, images,
    /// SVGs, fonts), deduplicated, in first-load order.
    loaded_files: Arc<Mutex<Vec<PathBuf>>>,
    failures: Arc<Mutex<Vec<NetFailure>>>,
    /// Every local file that was asked for and could not be read.
    missing_files: Mutex<Vec<PathBuf>>,
    /// Number of responses (success or error) handed to Blitz so far.
    delivered: AtomicUsize,
    /// Raster images decoded since the last [`FileNetProvider::take_decoded`].
    decoded: Mutex<Vec<DecodedImage>>,
}

impl FileNetProvider {
    /// Creates a provider. `base_url` is only used by [`FileNetProvider::resolve`] for callers
    /// that want to resolve raw `href`s themselves; Blitz resolves document-relative URLs against
    /// `DocumentConfig::base_url` before calling [`NetProvider::fetch`].
    pub fn new(base_url: Option<Url>) -> Self {
        Self {
            base_url,
            ..Self::default()
        }
    }

    /// Convenience constructor resolving relative URLs against a directory on disk.
    pub fn for_dir(dir: &Path) -> Self {
        let base = std::fs::canonicalize(dir)
            .ok()
            .and_then(|dir| Url::from_directory_path(dir).ok());
        Self::new(base)
    }

    pub fn base_url(&self) -> Option<&Url> {
        self.base_url.as_ref()
    }

    /// Resolves a raw (possibly relative) URL against the provider's base URL.
    pub fn resolve(&self, raw: &str) -> Option<Url> {
        match &self.base_url {
            Some(base) => base.join(raw).ok(),
            None => Url::parse(raw).ok(),
        }
    }

    /// Shared handle to the list of local files loaded so far.
    pub fn loaded_files_handle(&self) -> Arc<Mutex<Vec<PathBuf>>> {
        Arc::clone(&self.loaded_files)
    }

    /// Snapshot of every local file loaded so far (deduplicated, in load order).
    pub fn loaded_files(&self) -> Vec<PathBuf> {
        lock(&self.loaded_files).clone()
    }

    /// Snapshot of every request that failed.
    pub fn failures(&self) -> Vec<NetFailure> {
        lock(&self.failures).clone()
    }

    /// The local files that could not be read. The document would look different with them.
    pub fn missing_files(&self) -> Vec<PathBuf> {
        lock(&self.missing_files).clone()
    }

    /// Number of responses (bytes or errors) delivered to Blitz so far. A change across a
    /// `resolve` means new resources are waiting on the document's channel.
    pub fn delivered_count(&self) -> usize {
        self.delivered.load(Ordering::SeqCst)
    }

    /// Takes the raster images decoded so far. Each is counted as delivered, but the document
    /// only sees it once the owner passes it to `BaseDocument::load_resource`.
    pub fn take_decoded(&self) -> Vec<DecodedImage> {
        std::mem::take(&mut *lock(&self.decoded))
    }

    /// Clears recorded files and failures (the delivered counter keeps counting).
    pub fn reset_tracking(&self) {
        lock(&self.loaded_files).clear();
        lock(&self.failures).clear();
        lock(&self.missing_files).clear();
    }

    /// Loads `url` synchronously, returning the bytes plus the local file path (for `file://`).
    pub fn load(&self, url: &Url) -> Result<(Vec<u8>, Option<PathBuf>), String> {
        match url.scheme() {
            "file" => {
                let path = url
                    .to_file_path()
                    .map_err(|()| format!("not a local file path: {url}"))?;
                if path.is_dir() {
                    return Err(format!("{} is a directory", path.display()));
                }
                let data = std::fs::read(&path)
                    .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
                let path = std::fs::canonicalize(&path).unwrap_or(path);
                Ok((data, Some(path)))
            }
            "data" => decode_data_url(url).map(|(_, data)| (data, None)),
            "http" | "https" => Err(format!(
                "external network access is disabled for local artboards: {url}"
            )),
            other => Err(format!("unsupported URL scheme `{other}`: {url}")),
        }
    }

    fn record_file(&self, path: PathBuf) {
        let mut files = lock(&self.loaded_files);
        if !files.contains(&path) {
            files.push(path);
        }
    }

    fn record_failure(&self, url: &str, reason: &str) {
        lock(&self.failures).push(NetFailure {
            url: short_url(url),
            reason: reason.to_string(),
        });
    }
}

impl NetProvider for FileNetProvider {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        // Blitz matches image responses to waiting nodes by the exact request URL string, so the
        // resolved URL handed back must be `request.url` verbatim (never a canonicalised path).
        let url_str = request.url.as_str().to_string();
        if request.signal.as_ref().is_some_and(|s| s.aborted()) {
            self.delivered.fetch_add(1, Ordering::SeqCst);
            handler.error(url_str, "request aborted".to_string());
            return;
        }
        match self.load(&request.url) {
            Ok((data, path)) => {
                if let Some(path) = path {
                    self.record_file(path);
                }
                tracing::trace!(url = %short_url(&url_str), bytes = data.len(), "local resource loaded");
                self.delivered.fetch_add(1, Ordering::SeqCst);
                // Only an image request is ever answered with raster image bytes, so the
                // handler given here is Blitz's image handler, and it is not needed.
                if let Some((width, height, rgba)) = decode_image_shared(&data) {
                    lock(&self.decoded).push(DecodedImage {
                        url: url_str,
                        width,
                        height,
                        rgba,
                    });
                    return;
                }
                handler.bytes(url_str, Bytes::from(data));
            }
            Err(reason) => {
                tracing::debug!(url = %short_url(&url_str), %reason, "local resource failed");
                self.record_failure(&url_str, &reason);
                if let Ok(path) = request.url.to_file_path() {
                    lock(&self.missing_files).push(path);
                }
                self.delivered.fetch_add(1, Ordering::SeqCst);
                handler.error(url_str, reason);
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn short_url(url: &str) -> String {
    const MAX: usize = 96;
    if url.len() <= MAX {
        return url.to_string();
    }
    let mut end = MAX;
    while !url.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &url[..end])
}

/// Decodes a `data:[<mediatype>][;base64],<data>` URL into `(mime_type, bytes)`.
///
/// Follows the WHATWG data-URL processor loosely: the fragment is ignored, the body is
/// percent-decoded, and `;base64` bodies are decoded forgivingly (ASCII whitespace skipped,
/// padding optional, URL-safe alphabet accepted).
pub fn decode_data_url(url: &Url) -> Result<(String, Vec<u8>), String> {
    if url.scheme() != "data" {
        return Err(format!("not a data: URL: {}", short_url(url.as_str())));
    }
    // Everything after `data:` up to (excluding) the fragment.
    let rest = &url[Position::BeforePath..Position::AfterQuery];
    let (meta, body) = rest
        .split_once(',')
        .ok_or_else(|| "malformed data: URL (missing ',')".to_string())?;

    let meta = meta.trim();
    let (mime, is_base64) = match meta.rsplit_once(';') {
        Some((mime, last)) if last.trim().eq_ignore_ascii_case("base64") => (mime.trim(), true),
        _ => (meta, false),
    };
    let mime = if mime.is_empty() || mime.starts_with(';') {
        format!("text/plain{mime}")
    } else {
        mime.to_string()
    };

    let raw = percent_decode(body.as_bytes());
    let data = if is_base64 {
        base64_decode(&raw).ok_or_else(|| "invalid base64 in data: URL".to_string())?
    } else {
        raw
    };
    Ok((mime, data))
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (hex(input[i + 1]), hex(input[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    fn value(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a') as u32 + 26),
            b'0'..=b'9' => Some((b - b'0') as u32 + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut seen_padding = false;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            seen_padding = true;
            continue;
        }
        if seen_padding {
            // Data after padding is invalid.
            return None;
        }
        acc = (acc << 6) | value(b)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // A single dangling sextet can't encode a byte.
    if bits >= 6 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[derive(Default)]
    struct Outcome {
        bytes: Mutex<Option<(String, Vec<u8>)>>,
        error: Mutex<Option<(String, String)>>,
        called: AtomicBool,
    }

    struct Capture(Arc<Outcome>);
    impl NetHandler for Capture {
        fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
            self.0.called.store(true, Ordering::SeqCst);
            *self.0.bytes.lock().unwrap() = Some((resolved_url, bytes.to_vec()));
        }
        fn error(self: Box<Self>, url: String, error: String) {
            self.0.called.store(true, Ordering::SeqCst);
            *self.0.error.lock().unwrap() = Some((url, error));
        }
    }

    fn fetch(provider: &FileNetProvider, url: &str) -> Arc<Outcome> {
        let outcome = Arc::new(Outcome::default());
        provider.fetch(
            0,
            Request::get(Url::parse(url).unwrap()),
            Box::new(Capture(outcome.clone())),
        );
        assert!(
            outcome.called.load(Ordering::SeqCst),
            "handler must be called synchronously"
        );
        outcome
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "canvas-html-net-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_file_urls_with_percent_encoding_and_tracks_them() {
        let dir = temp_dir("file");
        std::fs::write(dir.join("my tokens.css"), ":root { --x: 1px; }").unwrap();
        let provider = FileNetProvider::for_dir(&dir);
        let url = provider.resolve("./my%20tokens.css?v=2#frag").unwrap();
        let outcome = fetch(&provider, url.as_str());
        let (resolved, data) = outcome.bytes.lock().unwrap().clone().unwrap();
        assert_eq!(
            resolved,
            url.as_str(),
            "resolved URL must be the request URL"
        );
        assert_eq!(data, b":root { --x: 1px; }");
        let loaded = provider.loaded_files();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].ends_with("my tokens.css"));

        // Loading twice does not duplicate the tracked file.
        fetch(&provider, url.as_str());
        assert_eq!(provider.loaded_files().len(), 1);
        assert_eq!(provider.delivered_count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_and_http_fail_fast() {
        let dir = temp_dir("missing");
        let provider = FileNetProvider::for_dir(&dir);
        let missing = provider.resolve("nope.css").unwrap();
        let outcome = fetch(&provider, missing.as_str());
        assert!(outcome.bytes.lock().unwrap().is_none());
        assert!(outcome.error.lock().unwrap().is_some());

        let outcome = fetch(&provider, "https://fonts.example.com/inter.css");
        let (_, err) = outcome.error.lock().unwrap().clone().unwrap();
        assert!(err.contains("network"));
        assert_eq!(provider.failures().len(), 2);
        assert!(provider.loaded_files().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_data_urls() {
        let url = Url::parse("data:image/svg+xml;base64,PHN2Zy8+").unwrap();
        assert_eq!(
            decode_data_url(&url).unwrap(),
            ("image/svg+xml".to_string(), b"<svg/>".to_vec())
        );

        let url = Url::parse("data:image/svg+xml;utf8,%3Csvg%20fill='%23fff'%2F%3E").unwrap();
        assert_eq!(
            decode_data_url(&url).unwrap().1,
            b"<svg fill='#fff'/>".to_vec()
        );

        let url = Url::parse("data:,Hello%2C%20World").unwrap();
        assert_eq!(
            decode_data_url(&url).unwrap(),
            ("text/plain".to_string(), b"Hello, World".to_vec())
        );

        // Unpadded + whitespace-tolerant base64.
        let url = Url::parse("data:text/plain;base64,SGVs bG8").unwrap();
        assert_eq!(decode_data_url(&url).unwrap().1, b"Hello".to_vec());

        // Cyrillic text stays byte-exact.
        let url = Url::parse("data:text/plain;charset=utf-8,%D0%9F%D1%80%D0%B8%D0%B2%D0%B5%D1%82")
            .unwrap();
        assert_eq!(
            decode_data_url(&url).unwrap().1,
            "Привет".as_bytes().to_vec()
        );

        let provider = FileNetProvider::default();
        let outcome = fetch(&provider, "data:text/css,body%7Bcolor:red%7D");
        assert_eq!(
            outcome.bytes.lock().unwrap().clone().unwrap().1,
            b"body{color:red}".to_vec()
        );
        assert!(provider.loaded_files().is_empty());
    }

    #[test]
    fn rejects_invalid_base64() {
        assert!(base64_decode(b"A").is_none());
        assert!(base64_decode(b"QQ==QQ").is_none());
        assert_eq!(base64_decode(b"QQ==").unwrap(), b"A".to_vec());
    }
}
