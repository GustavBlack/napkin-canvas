//! [`ArtboardDoc`]: a live Blitz (`stylo` + `taffy` + `parley`) document for one HTML artboard,
//! paired with its lossless [`SourceMap`] and content revision.
//!
//! # Resource loading
//!
//! Documents are built with a synchronous [`FileNetProvider`], so every sub-resource request
//! is answered inside Blitz's `NetProvider::fetch` call. In `blitz-dom` 0.3.0-beta.7 those
//! answers travel as `DocumentEvent::ResourceLoad` messages on the document's mpsc channel:
//!
//! 1. Parsing a `<link rel="stylesheet">` in `<head>` registers a *pending critical resource*
//!    and calls `fetch`; our provider immediately sends the parsed sheet onto the channel.
//! 2. `BaseDocument::resolve_frame` first runs `handle_messages()` → `load_resource()`, which
//!    attaches the sheet (`add_stylesheet_for_node`), fetches its `@font-face` fonts (also
//!    answered synchronously and drained by the same loop) and clears the pending flag. Only
//!    then does it restyle and lay out, so `./tokens.css` variables apply on the first resolve.
//! 3. CSS `background-image`s are only requested *during* that resolve, so their responses sit
//!    on the channel until the next one. [`ArtboardDoc`] therefore resolves again while the
//!    provider's delivered-response counter keeps changing (bounded by `MAX_RESOLVE_PASSES`).
//!
//! `Document::poll` is not needed here: it only dispatches queued DOM events, not resource loads.

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blitz_dom::net::{Resource, ResourceLoadResponse};
use blitz_dom::util::ImageType;
use blitz_dom::{BaseDocument, DocumentConfig};
use blitz_html::HtmlDocument;
use blitz_traits::net::NetProvider;
use blitz_traits::shell::{ColorScheme, Viewport};
use parley::FontContext;
use sha2::{Digest, Sha256};
use url::Url;

use crate::net::{FileNetProvider, NetFailure};
use crate::source_map::SourceMap;

/// Default artboard viewport in CSS pixels (16:9 slide).
pub const DEFAULT_VIEWPORT: [u32; 2] = [1920, 1080];

/// Upper bound on resolve passes used to ingest resources discovered during a resolve.
const MAX_RESOLVE_PASSES: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum HtmlError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} is not valid UTF-8")]
    NotUtf8(PathBuf),
    #[error("cannot build a file:// base URL for {0}")]
    InvalidBasePath(PathBuf),
    #[error("artboard has no backing file on disk")]
    NoPath,
    #[error("invalid viewport {width}x{height} at scale {scale}")]
    InvalidViewport { width: u32, height: u32, scale: f32 },
}

/// One HTML artboard: source text + live Blitz document + source map.
pub struct ArtboardDoc {
    /// Canonical path of the backing `.html` file (if loaded from disk).
    pub path: Option<PathBuf>,
    /// Exact source text (byte offsets in `source_map` index into this).
    pub html: String,
    /// SHA-256 hex of `html`.
    pub revision: String,
    /// Layout viewport in CSS pixels.
    pub viewport: [u32; 2],
    /// HiDPI scale factor (device pixels per CSS pixel).
    pub scale: f32,
    pub source_map: SourceMap,
    /// True when [`Self::update_text_in_place`] updated `html`/`revision` with
    /// `sync_source_map = false` and `source_map` has not yet been re-parsed.
    pub(crate) source_map_dirty: bool,
    /// Local files (stylesheets, `@import`s, images, fonts) the document loaded, canonicalised.
    pub loaded_assets: Vec<PathBuf>,
    doc: HtmlDocument,
    net: Arc<FileNetProvider>,
    base_url: Option<Url>,
}

impl fmt::Debug for ArtboardDoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtboardDoc")
            .field("path", &self.path)
            .field("revision", &self.revision)
            .field("viewport", &self.viewport)
            .field("scale", &self.scale)
            .field("base_url", &self.base_url.as_ref().map(Url::as_str))
            .field("loaded_assets", &self.loaded_assets)
            .field("html_len", &self.html.len())
            .finish_non_exhaustive()
    }
}

impl ArtboardDoc {
    /// Loads an artboard from disk. Relative URLs (`./tokens.css`, `./assets/…`) resolve against
    /// the file's own `file://` URL and are loaded synchronously before layout.
    pub fn from_file(path: &Path, viewport: [u32; 2], scale: f32) -> Result<Self, HtmlError> {
        validate_viewport(viewport, scale)?;
        let canonical = std::fs::canonicalize(path).map_err(|source| HtmlError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let html = read_html(&canonical)?;
        let revision = content_revision(&html);
        Self::from_canonical_with_html(canonical, html, revision, viewport, scale)
    }

    /// Builds an artboard backed by `path` from already-read `html` and its precomputed
    /// `revision`, avoiding a redundant disk read and SHA-256 hash on cache misses.
    pub fn from_file_with_html(
        path: &Path,
        html: String,
        revision: String,
        viewport: [u32; 2],
        scale: f32,
    ) -> Result<Self, HtmlError> {
        validate_viewport(viewport, scale)?;
        let canonical = std::fs::canonicalize(path).map_err(|source| HtmlError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_canonical_with_html(canonical, html, revision, viewport, scale)
    }

    fn from_canonical_with_html(
        canonical: PathBuf,
        html: String,
        revision: String,
        viewport: [u32; 2],
        scale: f32,
    ) -> Result<Self, HtmlError> {
        let base_url = Url::from_file_path(&canonical)
            .map_err(|()| HtmlError::InvalidBasePath(canonical.clone()))?;
        Ok(Self::build(
            Some(canonical),
            html,
            Some(revision),
            Some(base_url),
            viewport,
            scale,
        ))
    }

    /// Builds an artboard from an HTML string. With `base_dir`, relative URLs resolve against
    /// that directory; without it, only absolute `file://` and `data:` URLs load.
    pub fn from_html(
        html: String,
        base_dir: Option<&Path>,
        viewport: [u32; 2],
        scale: f32,
    ) -> Result<Self, HtmlError> {
        validate_viewport(viewport, scale)?;
        let base_url = match base_dir {
            Some(dir) => {
                let dir = std::fs::canonicalize(dir).map_err(|source| HtmlError::Io {
                    path: dir.to_path_buf(),
                    source,
                })?;
                Some(
                    Url::from_directory_path(&dir)
                        .map_err(|()| HtmlError::InvalidBasePath(dir.clone()))?,
                )
            }
            None => None,
        };
        Ok(Self::build(None, html, None, base_url, viewport, scale))
    }

    fn build(
        path: Option<PathBuf>,
        html: String,
        revision: Option<String>,
        base_url: Option<Url>,
        viewport: [u32; 2],
        scale: f32,
    ) -> Self {
        let (doc, net) = build_document(&html, base_url.as_ref(), viewport, scale);
        let revision = revision.unwrap_or_else(|| content_revision(&html));
        let source_map = SourceMap::parse(&html);
        let loaded_assets = net.loaded_files();
        Self {
            path,
            html,
            revision,
            viewport,
            scale,
            source_map,
            source_map_dirty: false,
            loaded_assets,
            doc,
            net,
            base_url,
        }
    }

    /// Re-parses `html` from scratch at the current viewport, scale and base URL (linked
    /// stylesheets and assets are re-read from disk).
    pub fn reload_html(&mut self, html: String) -> Result<(), HtmlError> {
        let (doc, net) = build_document(&html, self.base_url.as_ref(), self.viewport, self.scale);
        self.revision = content_revision(&html);
        self.source_map = SourceMap::parse(&html);
        self.source_map_dirty = false;
        self.loaded_assets = net.loaded_files();
        self.html = html;
        self.doc = doc;
        self.net = net;
        Ok(())
    }

    /// Re-reads the backing file; rebuilds and returns `true` only if its SHA-256 changed.
    /// Always ensures `source_map` is synchronized with `html` (even when `revision` already
    /// matches after a transient in-place preview edit).
    pub fn reload_from_disk(&mut self) -> Result<bool, HtmlError> {
        let path = self.path.clone().ok_or(HtmlError::NoPath)?;
        let html = read_html(&path)?;
        if content_revision(&html) == self.revision {
            self.sync_source_map();
            return Ok(false);
        }
        self.reload_html(html)?;
        Ok(true)
    }

    /// Re-parses [`Self::source_map`] from [`Self::html`] if a prior [`Self::update_text_in_place`]
    /// skipped it (`sync_source_map = false`). Cheap no-op when already in sync.
    pub fn sync_source_map(&mut self) {
        if self.source_map_dirty {
            self.source_map = SourceMap::parse(&self.html);
            self.source_map_dirty = false;
        }
    }

    /// Rebuilds the document from the current `html`, re-reading every linked asset. Use when a
    /// dependency (e.g. a shared `tokens.css`, see [`ArtboardDoc::depends_on`]) changed on disk.
    pub fn reload_assets(&mut self) -> Result<(), HtmlError> {
        let html = std::mem::take(&mut self.html);
        self.reload_html(html)
    }

    /// Whether the document loaded `path` (compared after canonicalisation).
    pub fn depends_on(&self, path: &Path) -> bool {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.loaded_assets.iter().any(|p| *p == canonical)
    }

    /// Changes the layout viewport (CSS px) and HiDPI scale, then restyles and relays out.
    /// Invalid values are clamped (`>= 1` px, finite positive scale).
    pub fn set_viewport(&mut self, viewport: [u32; 2], scale: f32) {
        let viewport = [viewport[0].max(1), viewport[1].max(1)];
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if viewport == self.viewport && scale == self.scale {
            return;
        }
        self.viewport = viewport;
        self.scale = scale;
        self.doc.set_viewport(make_viewport(viewport, scale));
        settle(&mut self.doc, &self.net);
        self.loaded_assets = self.net.loaded_files();
    }

    /// Restyles and relays out after DOM mutations made through [`ArtboardDoc::base_doc_mut`]
    /// (e.g. live text-edit previews), ingesting any resources the mutation requested.
    pub fn resolve(&mut self) {
        settle(&mut self.doc, &self.net);
        self.loaded_assets = self.net.loaded_files();
    }

    /// Updates a single plain-text element's DOM text node in place without re-parsing HTML,
    /// stylesheets, or linked assets, then runs incremental Blitz restyle/layout.
    ///
    /// Succeeds only when `selector` resolves to a non-raw-text element containing a single
    /// [`blitz_dom::NodeData::Text`] child (no child elements or comments), preserving the
    /// text node's existing leading/trailing whitespace so it matches [`crate::patch_text`].
    /// On any other shape returns `Err(new_html)` untouched so callers can fall back to
    /// [`Self::reload_html`].
    ///
    /// Pass `sync_source_map = false` for transient live-typing previews where `source_map`
    /// byte spans are not consulted, or `true` when committing a permanent edit (such as
    /// `artboard.patch`).
    pub fn update_text_in_place(
        &mut self,
        selector: &str,
        new_text: &str,
        new_html: String,
        new_revision: Option<String>,
        sync_source_map: bool,
    ) -> Result<(), String> {
        let Some(elem_id) = crate::hit_test::find_element_node_id(self, selector) else {
            return Err(new_html);
        };
        let (text_id, replacement) = {
            let base: &BaseDocument = &self.doc;
            let Some(elem) = base.get_node(elem_id) else {
                return Err(new_html);
            };
            let Some(data) = elem.element_data() else {
                return Err(new_html);
            };
            let tag = data.name.local.as_ref();
            if matches!(
                tag,
                "script" | "style" | "textarea" | "title" | "option" | "noscript" | "template"
            ) {
                return Err(new_html);
            }
            if elem.children.len() != 1 {
                return Err(new_html);
            }
            let child_id = elem.children[0];
            let Some(child) = base.get_node(child_id) else {
                return Err(new_html);
            };
            let Some(text_data) = child.text_data() else {
                return Err(new_html);
            };
            let existing = text_data.content.as_str();
            let trimmed_start = existing.trim_start();
            if trimmed_start.is_empty() {
                return Err(new_html);
            }
            let lead_len = existing.len() - trimmed_start.len();
            let trail_len = existing.len() - existing.trim_end().len();
            let mut replacement = String::with_capacity(lead_len + new_text.len() + trail_len);
            replacement.push_str(&existing[..lead_len]);
            replacement.push_str(new_text);
            replacement.push_str(&existing[existing.len() - trail_len..]);
            (child_id, replacement)
        };
        {
            let mut mutator = self.doc.mutate();
            mutator.set_node_text(text_id, &replacement);
        }
        let now = self.doc.time_origin();
        ingest_decoded_images(&mut self.doc, &self.net);
        self.doc.resolve_frame(now);
        self.revision = new_revision.unwrap_or_else(|| content_revision(&new_html));
        if sync_source_map {
            self.source_map = SourceMap::parse(&new_html);
            self.source_map_dirty = false;
        } else {
            self.source_map_dirty = true;
        }
        self.html = new_html;
        Ok(())
    }

    /// The font file the text of element `node_id` (an [`ElementHit::node_id`]) is set in:
    /// the face of the first run of glyphs in its own lines, or in those of the nearest
    /// ancestor that lays its text out. An `@font-face` file of the workspace is not a font
    /// the system can be asked for by name; this is the only way to draw with it.
    ///
    /// [`ElementHit::node_id`]: canvas_model::ElementHit
    pub fn text_face(&self, node_id: usize) -> Option<peniko::FontData> {
        use parley::layout::PositionedLayoutItem;
        let doc = self.base_doc();
        let mut node = doc.get_node(blitz_dom::NodeId::from_u64(node_id as u64))?;
        loop {
            let lines = node
                .element_data()
                .and_then(|element| element.inline_layout_data.as_ref());
            if let Some(lines) = lines {
                return lines.layout.lines().flat_map(|line| line.items()).find_map(
                    |item| match item {
                        PositionedLayoutItem::GlyphRun(glyphs) => Some(glyphs.run().font().clone()),
                        _ => None,
                    },
                );
            }
            node = doc.get_node(node.parent?)?;
        }
    }

    pub fn base_doc(&self) -> &BaseDocument {
        &self.doc
    }

    pub fn base_doc_mut(&mut self) -> &mut BaseDocument {
        &mut self.doc
    }

    pub fn html_document(&self) -> &HtmlDocument {
        &self.doc
    }

    pub fn html_document_mut(&mut self) -> &mut HtmlDocument {
        &mut self.doc
    }

    /// The `file://` URL relative resources resolve against.
    pub fn base_url(&self) -> Option<&Url> {
        self.base_url.as_ref()
    }

    /// The local files the document asked for that could not be read, as whole paths
    /// ([`Self::net_failures`] has them shortened, for showing).
    pub fn missing_files(&self) -> Vec<PathBuf> {
        self.net.missing_files()
    }

    /// Sub-resource requests that failed (missing files, blocked network URLs, bad data URIs).
    pub fn net_failures(&self) -> Vec<NetFailure> {
        self.net.failures()
    }

    /// Document `<title>` text with whitespace collapsed, if non-empty.
    pub fn title(&self) -> Option<String> {
        let title = self.doc.find_title_node()?.text_content();
        let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
        (!collapsed.is_empty()).then_some(collapsed)
    }

    /// Viewport in device pixels (`viewport * scale`, rounded).
    pub fn physical_size(&self) -> [u32; 2] {
        physical_size(self.viewport, self.scale)
    }
}

/// SHA-256 hex digest of an artboard's source text (the `revision` stored on cards).
pub fn content_revision(html: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(html.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn validate_viewport(viewport: [u32; 2], scale: f32) -> Result<(), HtmlError> {
    if viewport[0] == 0 || viewport[1] == 0 || !scale.is_finite() || scale <= 0.0 {
        return Err(HtmlError::InvalidViewport {
            width: viewport[0],
            height: viewport[1],
            scale,
        });
    }
    Ok(())
}

fn read_html(path: &Path) -> Result<String, HtmlError> {
    let bytes = std::fs::read(path).map_err(|source| HtmlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    String::from_utf8(bytes).map_err(|_| HtmlError::NotUtf8(path.to_path_buf()))
}

fn physical_size(viewport: [u32; 2], scale: f32) -> [u32; 2] {
    [
        ((viewport[0] as f32) * scale).round().max(1.0) as u32,
        ((viewport[1] as f32) * scale).round().max(1.0) as u32,
    ]
}

/// Blitz's `Viewport::new` takes the *physical* window size; layout runs at
/// `window_size / scale` CSS px, so the CSS viewport is multiplied by `scale` here.
fn make_viewport(viewport: [u32; 2], scale: f32) -> Viewport {
    let [w, h] = physical_size(viewport, scale);
    Viewport::new(w, h, scale, ColorScheme::Light)
}

thread_local! {
    /// Shared per-thread Parley font database and blob cache so loading or hot-reloading
    /// artboards never rescans system fonts or re-reads font files into distinct `Blob` IDs.
    /// Sharing `source_cache` is also essential for `anyrender_skia`'s typeface cache and
    /// Skia PDF's `SkTypeface::uniqueID()` deduplication across multi-page decks.
    static SHARED_FONT_CTX: RefCell<FontContext> = RefCell::new(new_shared_font_context());
}

fn new_shared_font_context() -> FontContext {
    use std::sync::{Mutex, OnceLock};

    static GLOBAL_FONT_CTX: OnceLock<Mutex<FontContext>> = OnceLock::new();
    let global = GLOBAL_FONT_CTX.get_or_init(|| {
        let mut ctx = FontContext::new();
        ctx.collection.make_shared();
        ctx.source_cache.make_shared();
        Mutex::new(ctx)
    });
    global
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn shared_font_context() -> FontContext {
    SHARED_FONT_CTX.with(|ctx| ctx.borrow().clone())
}

pub(crate) fn with_shared_font_context<R>(f: impl FnOnce(&mut FontContext) -> R) -> R {
    SHARED_FONT_CTX.with(|ctx| f(&mut ctx.borrow_mut()))
}

fn build_document(
    html: &str,
    base_url: Option<&Url>,
    viewport: [u32; 2],
    scale: f32,
) -> (HtmlDocument, Arc<FileNetProvider>) {
    let net = Arc::new(FileNetProvider::new(base_url.cloned()));
    let config = DocumentConfig {
        viewport: Some(make_viewport(viewport, scale)),
        base_url: base_url.map(|url| url.to_string()),
        net_provider: Some(Arc::clone(&net) as Arc<dyn NetProvider>),
        font_ctx: Some(shared_font_context()),
        ..DocumentConfig::default()
    };
    // Parsing runs the mutator, which issues (and, with our provider, completes) every
    // `<link>`/`<img>` fetch before `from_html` returns.
    let mut doc = HtmlDocument::from_html(html, config);
    settle(&mut doc, &net);
    (doc, net)
}

/// Hands the document the raster images `net` decoded for it since the last call.
fn ingest_decoded_images(doc: &mut BaseDocument, net: &FileNetProvider) {
    for image in net.take_decoded() {
        doc.load_resource(ResourceLoadResponse {
            // Images never block rendering, so no pending request carries this id.
            request_id: usize::MAX,
            node_id: None,
            resolved_url: Some(image.url),
            // The document applies the pixels to whichever nodes wait on the URL, as an
            // image, background or mask; the kind given here is not read.
            result: Ok(Resource::Image(
                ImageType::Image,
                image.width,
                image.height,
                image.rgba,
            )),
        });
    }
}

/// Resolves style + layout until no new resource responses arrive during a pass.
fn settle(doc: &mut BaseDocument, net: &FileNetProvider) {
    let now = doc.time_origin();
    for pass in 0..MAX_RESOLVE_PASSES {
        let delivered_before = net.delivered_count();
        ingest_decoded_images(doc, net);
        doc.resolve_frame(now);
        let blocked = doc.has_pending_critical_resources();
        if !blocked && net.delivered_count() == delivered_before {
            return;
        }
        tracing::trace!(pass, blocked, "re-resolving to ingest late resources");
    }
    if doc.has_pending_critical_resources() {
        tracing::warn!("artboard still has pending render-blocking resources after settling");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck")
    }

    fn element_by_class<'a>(doc: &'a BaseDocument, class: &str) -> Option<&'a blitz_dom::Node> {
        blitz_dom::traversal::TreeTraverser::new(doc)
            .map(|id| doc.get_node(id).unwrap())
            .find(|node| {
                node.attr(blitz_dom::local_name!("class"))
                    .is_some_and(|c| c.split_whitespace().any(|c| c == class))
            })
    }

    #[test]
    fn linked_tokens_css_applies_before_layout() {
        let path = deck_dir().join("01-cover.html");
        let artboard = ArtboardDoc::from_file(&path, DEFAULT_VIEWPORT, 1.0).unwrap();
        let doc = artboard.base_doc();

        // tokens.css was read from disk and is tracked as a dependency.
        assert!(
            artboard
                .loaded_assets
                .iter()
                .any(|p| p.ends_with("demo-deck/tokens.css")),
            "loaded assets: {:?}",
            artboard.loaded_assets
        );
        assert!(artboard.depends_on(&deck_dir().join("tokens.css")));
        assert!(artboard.net_failures().is_empty());
        assert!(!doc.has_pending_critical_resources());

        // `.slide` is only sized by tokens.css (1920x1080, padding 72/84/68, flex column).
        let slide = element_by_class(doc, "slide").expect(".slide element");
        let layout = slide.final_layout();
        assert_eq!(layout.size.width, 1920.0);
        assert_eq!(layout.size.height, 1080.0);
        assert_eq!(layout.padding.left, 84.0);
        assert_eq!(layout.padding.top, 72.0);
        assert_eq!(doc.resolved_style_value(slide.id, "display"), "flex");

        // A CSS variable from tokens.css resolves (`--font-sans` on the root).
        let html_id = doc.root_element().id;
        let font = doc.resolved_style_value(html_id, "font-family");
        assert!(font.contains("Helvetica Neue"), "font-family = {font}");
    }

    #[test]
    fn title_revision_and_reload() {
        let path = deck_dir().join("01-cover.html");
        let mut artboard = ArtboardDoc::from_file(&path, DEFAULT_VIEWPORT, 2.0).unwrap();
        assert_eq!(
            artboard.title().as_deref(),
            Some("01 · Cover — Napkin Canvas")
        );
        assert_eq!(artboard.revision, content_revision(&artboard.html));
        assert_eq!(artboard.revision.len(), 64);
        assert_eq!(artboard.physical_size(), [3840, 2160]);
        // Layout stays in CSS px regardless of scale.
        let slide = element_by_class(artboard.base_doc(), "slide").unwrap();
        assert_eq!(slide.final_layout().size.width, 1920.0);

        assert!(!artboard.reload_from_disk().unwrap(), "unchanged file");

        let edited = artboard.html.replace(
            "<title>01 · Cover — Napkin Canvas</title>",
            "<title>Edited</title>",
        );
        artboard.reload_html(edited).unwrap();
        assert_eq!(artboard.title().as_deref(), Some("Edited"));
        assert!(artboard.depends_on(&deck_dir().join("tokens.css")));

        // The file on disk differs from the in-memory edit, so a disk reload rebuilds.
        assert!(artboard.reload_from_disk().unwrap());
        assert_eq!(
            artboard.title().as_deref(),
            Some("01 · Cover — Napkin Canvas")
        );
    }

    #[test]
    fn set_viewport_relayouts_and_reevaluates_media_queries() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0 }
            .box { width: 100%; height: 10px }
            @media (max-width: 800px) { .box { height: 20px } }
        </style></head><body><div class="box"></div></body></html>"#;
        let mut artboard =
            ArtboardDoc::from_html(html.to_string(), None, [1200, 600], 1.0).unwrap();
        let id = element_by_class(artboard.base_doc(), "box").unwrap().id;
        let size = |a: &ArtboardDoc| a.base_doc().get_node(id).unwrap().final_layout().size;
        assert_eq!(size(&artboard).width, 1200.0);
        assert_eq!(size(&artboard).height, 10.0);

        artboard.set_viewport([640, 480], 2.0);
        assert_eq!(size(&artboard).width, 640.0);
        assert_eq!(size(&artboard).height, 20.0);
        assert_eq!(artboard.physical_size(), [1280, 960]);
    }

    /// Address of the decoded pixels behind the `<img>` or first background of `.class`.
    fn pixels_of(artboard: &ArtboardDoc, class: &str) -> *const u8 {
        let element = element_by_class(artboard.base_doc(), class)
            .and_then(|node| node.element_data())
            .unwrap();
        let raster = element.raster_image_data().or_else(|| {
            match &element.background_images.first()?.as_ref()?.image {
                blitz_dom::node::ImageData::Raster(raster) => Some(raster),
                _ => None,
            }
        });
        raster.expect("decoded image").data.data().as_ptr()
    }

    #[test]
    fn documents_share_the_decoded_pixels_of_an_image() {
        let dir = std::env::temp_dir().join(format!("canvas-html-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let picture = image::RgbaImage::from_fn(64, 48, |x, y| {
            image::Rgba([x as u8, y as u8, std::process::id() as u8, 255])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        std::fs::write(dir.join("shared.png"), &png).unwrap();

        let html = r#"<!doctype html><html><body>
            <img class="pic" src="shared.png">
            <div class="bg" style="background-image: url(shared.png); width: 9px; height: 9px"></div>
        </body></html>"#;
        let load =
            || ArtboardDoc::from_html(html.to_string(), Some(&dir), [800, 600], 1.0).unwrap();
        let (one, two) = (load(), load());

        // The image still lays out at its own size and reaches both kinds of node.
        let pic = element_by_class(one.base_doc(), "pic").unwrap();
        assert_eq!(pic.final_layout().size.width, 64.0);
        assert_eq!(pic.final_layout().size.height, 48.0);
        assert!(one.net_failures().is_empty());
        assert!(one.loaded_assets.iter().any(|p| p.ends_with("shared.png")));

        // One decode serves both documents, and both uses inside each.
        let pixels = pixels_of(&one, "pic");
        assert_eq!(pixels_of(&one, "bg"), pixels);
        assert_eq!(pixels_of(&two, "pic"), pixels);
        assert_eq!(pixels_of(&two, "bg"), pixels);
        let (width, height, rgba) = crate::decode_image_shared(&png).unwrap();
        assert_eq!((width, height, rgba.as_ptr()), (64, 48, pixels));
        assert_eq!(&rgba[..4], &[0, 0, std::process::id() as u8, 255]);

        // The pixels are freed with the last document that uses them.
        let alive = Arc::downgrade(&rgba);
        drop((one, rgba));
        assert!(alive.upgrade().is_some());
        drop(two);
        assert!(alive.upgrade().is_none());

        // Bytes that are not a raster image are left to Blitz.
        assert!(crate::decode_image_shared(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_none());
        assert!(crate::decode_image_shared(b".a { color: red }").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base_dir_relative_assets_and_network_isolation() {
        let dir = std::env::temp_dir().join(format!("canvas-html-doc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("css")).unwrap();
        std::fs::write(
            dir.join("css/base.css"),
            "@import './more.css'; .a { width: 33px }",
        )
        .unwrap();
        std::fs::write(dir.join("css/more.css"), ".a { height: 44px }").unwrap();
        // 1x1 transparent PNG as a CSS background (requested during resolve).
        std::fs::write(
            dir.join("dot.png"),
            [
                0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
                0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78,
                0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
                0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();
        let html = r#"<!doctype html><html><head>
            <link rel="stylesheet" href="css/base.css">
            <link rel="stylesheet" href="https://example.invalid/remote.css">
            <style>.b { background-image: url(dot.png); width: 5px; height: 5px }</style>
        </head><body><div class="a"></div><div class="b"></div>
        <img class="c" src="data:image/svg+xml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHdpZHRoPScxMicgaGVpZ2h0PSc3Jy8+">
        </body></html>"#;
        let artboard =
            ArtboardDoc::from_html(html.to_string(), Some(&dir), [800, 600], 1.0).unwrap();
        let doc = artboard.base_doc();
        assert!(!doc.has_pending_critical_resources());

        let a = element_by_class(doc, "a").unwrap();
        assert_eq!(a.final_layout().size.width, 33.0);
        assert_eq!(a.final_layout().size.height, 44.0, "@import applied");

        let img = element_by_class(doc, "c").unwrap();
        assert_eq!(img.final_layout().size.width, 12.0, "data: SVG image sized");
        assert_eq!(img.final_layout().size.height, 7.0);

        let names: Vec<_> = artboard
            .loaded_assets
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        for expected in ["base.css", "more.css", "dot.png"] {
            assert!(
                names.iter().any(|n| n == expected),
                "{expected} in {names:?}"
            );
        }
        let failures = artboard.net_failures();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].url.starts_with("https://example.invalid"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_file_with_html_matches_from_file() {
        let path = deck_dir().join("01-cover.html");
        let via_file = ArtboardDoc::from_file(&path, DEFAULT_VIEWPORT, 1.0).unwrap();
        let html = std::fs::read_to_string(&path).unwrap();
        let revision = content_revision(&html);
        let via_html =
            ArtboardDoc::from_file_with_html(&path, html, revision, DEFAULT_VIEWPORT, 1.0).unwrap();

        assert_eq!(via_html.path, via_file.path);
        assert_eq!(via_html.revision, via_file.revision);
        assert_eq!(via_html.base_url(), via_file.base_url());
        assert_eq!(via_html.loaded_assets, via_file.loaded_assets);
        assert_eq!(via_html.title(), via_file.title());
        assert_eq!(via_html.net_failures(), via_file.net_failures());

        let slide_a = element_by_class(via_file.base_doc(), "slide").unwrap();
        let slide_b = element_by_class(via_html.base_doc(), "slide").unwrap();
        assert_eq!(slide_a.final_layout().size, slide_b.final_layout().size);
    }

    #[test]
    fn rejects_bad_inputs() {
        assert!(matches!(
            ArtboardDoc::from_html(String::new(), None, [0, 10], 1.0),
            Err(HtmlError::InvalidViewport { .. })
        ));
        assert!(matches!(
            ArtboardDoc::from_file(Path::new("/definitely/missing.html"), DEFAULT_VIEWPORT, 1.0),
            Err(HtmlError::Io { .. })
        ));
        let mut doc = ArtboardDoc::from_html("<p>hi</p>".into(), None, [100, 100], 1.0).unwrap();
        assert!(matches!(doc.reload_from_disk(), Err(HtmlError::NoPath)));
        assert_eq!(doc.title(), None);
    }

    #[test]
    fn update_text_in_place_matches_reload_and_falls_back_for_complex_nodes() {
        let html = "<!doctype html><html><head><style>\
            body { margin: 0; font-family: sans-serif; }\
            .title { width: 120px; font-size: 20px; line-height: 24px; }\
            .mixed { width: 200px; }\
        </style></head><body>\
            <h1 class=\"title\">\n  Hi\n</h1>\
            <p class=\"mixed\">Hello <b>world</b></p>\
        </body></html>";
        let mut live = ArtboardDoc::from_html(html.into(), None, [400, 300], 1.0).unwrap();
        let initial_h = element_by_class(live.base_doc(), "title")
            .unwrap()
            .final_layout()
            .size
            .height;

        // Multi-step preview edits without syncing source_map keep matching and reflow.
        let step1 = html.replace("Hi", "Hello &amp; welcome");
        live.update_text_in_place(".title", "Hello & welcome", step1, None, false)
            .expect("step 1 in-place");
        let step2 = html.replace(
            "Hi",
            "Hello &amp; welcome to a much longer wrapped heading line",
        );
        live.update_text_in_place(
            ".title",
            "Hello & welcome to a much longer wrapped heading line",
            step2.clone(),
            None,
            true,
        )
        .expect("step 2 in-place");

        let mut fresh = ArtboardDoc::from_html(html.into(), None, [400, 300], 1.0).unwrap();
        fresh.reload_html(step2).unwrap();

        let live_title = element_by_class(live.base_doc(), "title").unwrap();
        let fresh_title = element_by_class(fresh.base_doc(), "title").unwrap();
        assert!(live_title.final_layout().size.height > initial_h);
        assert_eq!(
            live_title.final_layout().size,
            fresh_title.final_layout().size
        );
        assert_eq!(live_title.text_content(), fresh_title.text_content());
        assert_eq!(live.revision, fresh.revision);
        assert_eq!(live.html, fresh.html);

        // Mixed-child elements and raw-text tags return Err(new_html) untouched.
        let untouched_rev = live.revision.clone();
        let fallback = "<p>fallback</p>".to_string();
        assert_eq!(
            live.update_text_in_place(".mixed", "Nope", fallback.clone(), None, true),
            Err(fallback.clone())
        );
        assert_eq!(
            live.update_text_in_place("style", "Nope", fallback.clone(), None, true),
            Err(fallback)
        );
        assert_eq!(live.revision, untouched_rev);
    }
}
