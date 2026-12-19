//! Artboard document manager and lossless editing controller.
//!
//! [`ArtboardManager`] owns every live [`ArtboardDoc`] on the board (keyed by `card.id`), the
//! [`ArtboardCache`] that compiles them to `SkPicture`s, the small raster thumbnails drawn
//! when zoomed out, the decoded textures of `CardKind::Image` cards, and the optional
//! [`InlineTextEditor`] of Artboard Edit mode.
//!
//! Every source edit (inline text, nudge, resize, style, hide, delete) goes through
//! [`canvas_html`]'s byte-span mutators, so only the bytes the edit owns change on disk. Each
//! write:
//!
//! 1. snapshots the file's previous text onto a per-file [`History<String>`] (the source-level
//!    undo stack behind `Cmd+Z` / `Cmd+Shift+Z` in Artboard Edit mode),
//! 2. marks the [`SelfWriteGuard`] so the workspace watcher does not echo the change back,
//! 3. writes atomically ([`canvas_html::write_atomic`]),
//! 4. reloads every document backed by that file and recompiles its picture and thumbnail.
//!
//! Patch commands arrive in groups (`PushUndo` followed by one or more patches, e.g. a resize
//! from a left grip is a resize *and* a nudge). [`ArtboardManager::begin_undo_group`] /
//! [`ArtboardManager::end_undo_group`] make such a group a single undo step.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use canvas_html::{ArtboardDoc, InlineTextEditor, StylePatch, find_element_by_selector};
use canvas_model::{Board, Card, CardKind, ElementHit, History, Point};
use canvas_render::{
    ArtboardCache, InlineTextAlign, RenderError, inline_editor_metrics, reset_caret_blink,
};
use canvas_watch::SelfWriteGuard;
use skia_safe::{Font, Image, Picture};

use crate::AppError;

pub use canvas_render::THUMBNAIL_SCALE;
/// Undo steps kept per source file.
pub const HTML_HISTORY_CAPACITY: usize = 200;
/// Maximum number of live [`ArtboardDoc`] instances kept resident in memory at once.
/// Evicted artboards retain their compiled `SkPicture`, thumbnail, metadata, and undo history
/// and reload lazily when inspected or edited.
pub const MAX_LIVE_DOCS: usize = 24;
/// Device pixels per CSS pixel artboard documents are laid out at. Pictures are vector display
/// lists in CSS px, so they stay crisp at every zoom regardless.
const DOC_SCALE: f32 = 1.0;
/// How long a write of ours is recognised when its `artboard_reloaded` echo comes back.
const SELF_WRITE_ECHO: Duration = Duration::from_secs(10);

/// A pending multi-patch undo step (see [`ArtboardManager::begin_undo_group`]).
#[derive(Debug, Clone)]
struct UndoGroup {
    path: PathBuf,
    before: String,
    pushed: bool,
}

/// Why a card has no document or texture, remembered so a broken file is not re-parsed on
/// every board sync (a [`ArtboardManager::reload_path`] for it retries).
#[derive(Debug, Clone)]
struct LoadFailure {
    path: PathBuf,
    revision: Option<String>,
    error: String,
}

/// Lightweight metadata kept for every artboard on the board even after its [`ArtboardDoc`]
/// has been evicted from `docs`.
#[derive(Debug, Clone)]
struct ArtboardMeta {
    path: PathBuf,
    viewport: [u32; 2],
    revision: String,
    loaded_assets: Vec<PathBuf>,
    title: Option<String>,
    last_used: u64,
}

/// Live artboard documents, their compiled display lists and the lossless editing controller.
pub struct ArtboardManager {
    docs: HashMap<String, ArtboardDoc>,
    meta: HashMap<String, ArtboardMeta>,
    clock: u64,
    max_live_docs: usize,
    pinned_card: Option<String>,
    cache: ArtboardCache,
    pictures: HashMap<String, Picture>,
    thumbnails: HashMap<String, Image>,
    card_images: HashMap<String, Image>,
    image_paths: HashMap<String, PathBuf>,
    failures: HashMap<String, LoadFailure>,
    history: HashMap<PathBuf, History<String>>,
    inline_editor: Option<InlineTextEditor>,
    /// The artboard source the open inline editor's byte spans index.
    edit_base: Option<String>,
    preview_dirty: bool,
    undo_group: Option<UndoGroup>,
    self_writes: HashMap<PathBuf, (String, Instant)>,
    workspace_dir: Option<PathBuf>,
    thumbnail_scale: f32,
}

impl std::fmt::Debug for ArtboardManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtboardManager")
            .field("docs", &self.docs.len())
            .field("meta", &self.meta.len())
            .field("max_live_docs", &self.max_live_docs)
            .field("pinned_card", &self.pinned_card)
            .field("pictures", &self.pictures.len())
            .field("thumbnails", &self.thumbnails.len())
            .field("card_images", &self.card_images.len())
            .field("failures", &self.failures.len())
            .field("inline_editing", &self.inline_editor.is_some())
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

impl Default for ArtboardManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ArtboardManager {
    pub fn new() -> Self {
        Self {
            docs: HashMap::new(),
            meta: HashMap::new(),
            clock: 0,
            max_live_docs: MAX_LIVE_DOCS,
            pinned_card: None,
            cache: ArtboardCache::new(),
            pictures: HashMap::new(),
            thumbnails: HashMap::new(),
            card_images: HashMap::new(),
            image_paths: HashMap::new(),
            failures: HashMap::new(),
            history: HashMap::new(),
            inline_editor: None,
            edit_base: None,
            preview_dirty: false,
            undo_group: None,
            self_writes: HashMap::new(),
            workspace_dir: None,
            thumbnail_scale: THUMBNAIL_SCALE,
        }
    }

    /// Sets the maximum number of live [`ArtboardDoc`]s retained in memory (at least `1`) and
    /// immediately evicts excess idle documents.
    pub fn set_max_live_docs(&mut self, max: usize) {
        self.max_live_docs = max.max(1);
        self.evict_idle_docs();
    }

    /// Pins an artboard (e.g. the one open in Artboard Edit mode) so LRU eviction never drops
    /// its [`ArtboardDoc`]. Unpinning (or switching pins) runs eviction on any excess idle docs.
    pub fn set_pinned_artboard(&mut self, card_id: Option<&str>) {
        self.pinned_card = card_id.map(str::to_string);
        self.evict_idle_docs();
    }

    /// Ensures `card_id`'s [`ArtboardDoc`] is resident in memory, lazily reloading it from disk
    /// if it was evicted. Bumps its LRU timestamp and returns whether the document is loaded.
    pub fn ensure_doc(&mut self, card_id: &str) -> bool {
        if self.docs.contains_key(card_id) {
            self.touch(card_id);
            return true;
        }
        let Some((path, viewport, prev_revision)) = self
            .meta
            .get(card_id)
            .map(|m| (m.path.clone(), m.viewport, m.revision.clone()))
        else {
            return false;
        };
        match ArtboardDoc::from_file(&path, viewport, DOC_SCALE) {
            Ok(doc) => {
                let changed = doc.revision != prev_revision;
                self.failures.remove(card_id);
                self.docs.insert(card_id.to_string(), doc);
                self.update_meta_from_doc(card_id, Some(&path));
                if changed || !self.pictures.contains_key(card_id) {
                    self.compile(card_id);
                }
                self.evict_idle_docs_except(Some(card_id));
                true
            }
            Err(err) => {
                tracing::warn!(card = %card_id, path = %path.display(), %err, "artboard load failed");
                self.failures.insert(
                    card_id.to_string(),
                    LoadFailure {
                        path,
                        revision: Some(prev_revision),
                        error: err.to_string(),
                    },
                );
                false
            }
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn touch(&mut self, card_id: &str) {
        let tick = self.next_tick();
        if let Some(meta) = self.meta.get_mut(card_id) {
            meta.last_used = tick;
        }
    }

    fn update_meta_from_doc(&mut self, card_id: &str, fallback_path: Option<&Path>) {
        let Some(doc) = self.docs.get(card_id) else {
            return;
        };
        let Some(path) = doc
            .path
            .clone()
            .or_else(|| fallback_path.map(Path::to_path_buf))
            .or_else(|| self.meta.get(card_id).map(|m| m.path.clone()))
        else {
            return;
        };
        let viewport = doc.viewport;
        let revision = doc.revision.clone();
        let loaded_assets = doc.loaded_assets.clone();
        let title = doc.title();
        let last_used = self.next_tick();
        self.meta.insert(
            card_id.to_string(),
            ArtboardMeta {
                path,
                viewport,
                revision,
                loaded_assets,
                title,
                last_used,
            },
        );
    }

    fn evict_idle_docs(&mut self) {
        self.evict_idle_docs_except(None);
    }

    fn evict_idle_docs_except(&mut self, keep: Option<&str>) {
        let pinned = self.pinned_card.as_deref();
        let editing = self.inline_editor.as_ref().map(|e| e.artboard_id.as_str());
        while self.docs.len() > self.max_live_docs {
            let victim = self
                .docs
                .keys()
                .filter(|id| {
                    let id = id.as_str();
                    Some(id) != pinned && Some(id) != editing && Some(id) != keep
                })
                .min_by_key(|id| (self.meta.get(*id).map_or(0, |m| m.last_used), id.as_str()))
                .cloned();
            let Some(victim) = victim else {
                break;
            };
            self.docs.remove(&victim);
        }
    }

    // -- accessors ------------------------------------------------------------------------------

    /// Compiled artboard display lists keyed by card id (for `SceneState::artboard_pictures`).
    pub fn pictures(&self) -> &HashMap<String, Picture> {
        &self.pictures
    }

    /// Zoomed-out raster thumbnails keyed by card id (for `SceneState::artboard_images`).
    pub fn thumbnails(&self) -> &HashMap<String, Image> {
        &self.thumbnails
    }

    /// Decoded image-card textures keyed by card id (for `SceneState::card_images`).
    pub fn card_images(&self) -> &HashMap<String, Image> {
        &self.card_images
    }

    pub fn cache(&self) -> &ArtboardCache {
        &self.cache
    }

    pub fn doc(&self, card_id: &str) -> Option<&ArtboardDoc> {
        self.docs.get(card_id)
    }

    pub fn doc_mut(&mut self, card_id: &str) -> Option<&mut ArtboardDoc> {
        self.docs.get_mut(card_id)
    }

    /// Number of live artboard documents.
    pub fn doc_count(&self) -> usize {
        self.docs.len()
    }

    /// Canonical source file of a card's artboard.
    pub fn doc_path(&self, card_id: &str) -> Option<&Path> {
        self.docs
            .get(card_id)
            .and_then(|doc| doc.path.as_deref())
            .or_else(|| self.meta.get(card_id).map(|m| m.path.as_path()))
    }

    /// Why a card's artboard or image could not be loaded, if it could not.
    pub fn load_error(&self, card_id: &str) -> Option<&str> {
        self.failures.get(card_id).map(|f| f.error.as_str())
    }

    pub fn inline_editor(&self) -> Option<&InlineTextEditor> {
        self.inline_editor.as_ref()
    }

    /// Whether `card_id`'s source has an undo step.
    pub fn can_undo(&self, card_id: &str) -> bool {
        self.doc_path(card_id)
            .and_then(|path| self.history.get(path))
            .is_some_and(History::can_undo)
    }

    /// Whether `card_id`'s source has a redo step.
    pub fn can_redo(&self, card_id: &str) -> bool {
        self.doc_path(card_id)
            .and_then(|path| self.history.get(path))
            .is_some_and(History::can_redo)
    }

    // -- loading ----------------------------------------------------------------------------------

    /// Loads every artboard and image card on `board` that is new (or whose file, viewport or
    /// revision changed), compiling each artboard to an `SkPicture` plus a small raster
    /// thumbnail, and drops everything belonging to cards that left the board. Relative paths
    /// resolve against `workspace_dir`. Returns how many artboards/images were (re)loaded.
    pub fn sync_board_cards(&mut self, board: &Board, workspace_dir: &Path) -> usize {
        self.workspace_dir = Some(workspace_dir.to_path_buf());
        let mut live: HashSet<&str> = HashSet::new();
        let mut loaded = 0;
        for card in &board.cards {
            let changed = match card.kind {
                CardKind::Artboard => {
                    live.insert(card.id.as_str());
                    self.sync_artboard(card, workspace_dir)
                }
                CardKind::Image => {
                    live.insert(card.id.as_str());
                    self.sync_image(card, workspace_dir)
                }
                _ => false,
            };
            if changed {
                loaded += 1;
            }
        }
        let gone: Vec<String> = self
            .docs
            .keys()
            .chain(self.meta.keys())
            .chain(self.card_images.keys())
            .chain(self.failures.keys())
            .filter(|id| !live.contains(id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            self.forget_card(&id);
        }
        loaded
    }

    /// Reloads whatever depends on `path` after it changed on disk: artboards whose source it
    /// is (or that link it as a stylesheet/asset), image cards showing it, and cards whose
    /// earlier load failed on it. Pictures and thumbnails are recompiled. An
    /// `artboard_reloaded` echo of our own write is recognised and skipped. Returns how many
    /// cards were refreshed.
    pub fn reload_path(&mut self, path: &Path, board: &Board) -> usize {
        let target = canonical(path);
        let mut refreshed = 0;

        let editing = self.inline_editor.as_ref().map(|e| e.artboard_id.clone());
        let mut ids: Vec<String> = self
            .meta
            .iter()
            .filter(|(id, meta)| {
                editing.as_deref() != Some(id.as_str())
                    && (meta.path == target || meta.loaded_assets.iter().any(|p| *p == target))
            })
            .map(|(id, _)| id.clone())
            .collect();
        // Refresh already-resident documents first so evicted reloads do not evict a doc
        // that is still queued for refresh in this same pass.
        ids.sort_by_key(|id| !self.docs.contains_key(id));
        for id in ids {
            let echo = self.self_writes.get(&target).cloned();
            if self.docs.contains_key(&id) {
                let is_source =
                    self.docs.get(&id).and_then(|d| d.path.as_deref()) == Some(target.as_path());
                let reloaded = {
                    let Some(doc) = self.docs.get_mut(&id) else {
                        continue;
                    };
                    if is_source {
                        match doc.reload_from_disk() {
                            Ok(true) => true,
                            Ok(false) => {
                                let own_echo = echo.is_some_and(|(revision, at)| {
                                    revision == doc.revision && at.elapsed() < SELF_WRITE_ECHO
                                });
                                // Unchanged source: a linked stylesheet or asset changed instead.
                                !own_echo && doc.reload_assets().is_ok()
                            }
                            Err(err) => {
                                tracing::warn!(card = %id, %err, "artboard reload failed");
                                false
                            }
                        }
                    } else {
                        doc.reload_assets().is_ok()
                    }
                };
                if reloaded {
                    self.update_meta_from_doc(&id, None);
                    if self.compile(&id) {
                        refreshed += 1;
                    }
                }
            } else if let Some((src_path, viewport, prev_revision)) = self
                .meta
                .get(&id)
                .map(|m| (m.path.clone(), m.viewport, m.revision.clone()))
            {
                let is_source = src_path == target;
                if is_source {
                    let own_echo = echo.is_some_and(|(revision, at)| {
                        revision == prev_revision && at.elapsed() < SELF_WRITE_ECHO
                    });
                    if own_echo
                        && std::fs::read_to_string(&src_path).ok().is_some_and(|html| {
                            canvas_html::content_revision(&html) == prev_revision
                        })
                    {
                        continue;
                    }
                }
                match ArtboardDoc::from_file(&src_path, viewport, DOC_SCALE) {
                    Ok(doc) => {
                        self.docs.insert(id.clone(), doc);
                        self.update_meta_from_doc(&id, Some(&src_path));
                        if self.compile(&id) {
                            refreshed += 1;
                        }
                        self.evict_idle_docs();
                    }
                    Err(err) => {
                        tracing::warn!(card = %id, %err, "artboard reload failed");
                    }
                }
            }
        }

        let images: Vec<String> = self
            .image_paths
            .iter()
            .filter(|(_, p)| **p == target)
            .map(|(id, _)| id.clone())
            .collect();
        for id in images {
            match self.cache.load_image_cached(&target) {
                Ok(image) => {
                    self.card_images.insert(id, image);
                    refreshed += 1;
                }
                Err(err) => tracing::warn!(card = %id, %err, "image reload failed"),
            }
        }

        let retry: Vec<&Card> = board
            .cards
            .iter()
            .filter(|card| {
                self.failures
                    .get(&card.id)
                    .is_some_and(|f| f.path == target)
            })
            .collect();
        if let Some(base) = self.workspace_dir.clone() {
            for card in retry {
                self.failures.remove(&card.id);
                let ok = match card.kind {
                    CardKind::Artboard => self.sync_artboard(card, &base),
                    CardKind::Image => self.sync_image(card, &base),
                    _ => false,
                };
                if ok {
                    refreshed += 1;
                }
            }
        }
        refreshed
    }

    fn sync_artboard(&mut self, card: &Card, base: &Path) -> bool {
        let Some(path) = card
            .html_path
            .as_deref()
            .and_then(|raw| resolve_source_path(raw, base))
        else {
            self.forget_card(&card.id);
            return false;
        };
        let viewport = card.viewport_or_default();
        let editing = self
            .inline_editor
            .as_ref()
            .is_some_and(|e| e.artboard_id == card.id);

        if let Some(meta) = self.meta.get(&card.id).cloned()
            && meta.path == path
        {
            let viewport_changed = meta.viewport != viewport;
            let revision_changed = !editing
                && card
                    .revision
                    .as_deref()
                    .is_some_and(|revision| revision != meta.revision);
            let missing_picture = !self.pictures.contains_key(&card.id);

            if !viewport_changed && !revision_changed && !missing_picture {
                return false;
            }

            if let Some(doc) = self.docs.get_mut(&card.id) {
                let mut dirty = missing_picture;
                if doc.viewport != viewport {
                    doc.set_viewport(viewport, DOC_SCALE);
                    dirty = true;
                }
                if revision_changed {
                    match doc.reload_from_disk() {
                        Ok(changed) => dirty |= changed,
                        Err(err) => {
                            tracing::warn!(card = %card.id, %err, "artboard reload failed");
                        }
                    }
                }
                if dirty {
                    self.update_meta_from_doc(&card.id, Some(&path));
                    return self.compile(&card.id);
                }
                return false;
            }

            // Evicted artboard whose viewport, revision, or picture needs a refresh.
            return match ArtboardDoc::from_file(&path, viewport, DOC_SCALE) {
                Ok(doc) => {
                    let dirty =
                        viewport_changed || missing_picture || doc.revision != meta.revision;
                    self.failures.remove(&card.id);
                    self.docs.insert(card.id.clone(), doc);
                    self.update_meta_from_doc(&card.id, Some(&path));
                    let compiled = if dirty { self.compile(&card.id) } else { false };
                    self.evict_idle_docs();
                    compiled
                }
                Err(err) => {
                    tracing::warn!(card = %card.id, path = %path.display(), %err, "artboard reload failed");
                    false
                }
            };
        }
        if let Some(failure) = self.failures.get(&card.id)
            && failure.path == path
            && failure.revision == card.revision
        {
            return false;
        }

        match ArtboardDoc::from_file(&path, viewport, DOC_SCALE) {
            Ok(doc) => {
                self.failures.remove(&card.id);
                self.docs.insert(card.id.clone(), doc);
                self.update_meta_from_doc(&card.id, Some(&path));
                let compiled = self.compile(&card.id);
                self.evict_idle_docs();
                compiled
            }
            Err(err) => {
                tracing::warn!(card = %card.id, path = %path.display(), %err, "artboard load failed");
                self.drop_artboard(&card.id);
                self.failures.insert(
                    card.id.clone(),
                    LoadFailure {
                        path,
                        revision: card.revision.clone(),
                        error: err.to_string(),
                    },
                );
                false
            }
        }
    }

    fn sync_image(&mut self, card: &Card, base: &Path) -> bool {
        let Some(path) = card
            .image
            .as_deref()
            .and_then(|raw| resolve_source_path(raw, base))
        else {
            self.card_images.remove(&card.id);
            self.image_paths.remove(&card.id);
            return false;
        };
        if self.image_paths.get(&card.id) == Some(&path) && self.card_images.contains_key(&card.id)
        {
            return false;
        }
        if self
            .failures
            .get(&card.id)
            .is_some_and(|failure| failure.path == path)
        {
            return false;
        }
        match self.cache.load_image_cached(&path) {
            Ok(image) => {
                self.failures.remove(&card.id);
                self.card_images.insert(card.id.clone(), image);
                self.image_paths.insert(card.id.clone(), path);
                true
            }
            Err(err) => {
                tracing::warn!(card = %card.id, path = %path.display(), %err, "image load failed");
                self.card_images.remove(&card.id);
                self.image_paths.insert(card.id.clone(), path.clone());
                self.failures.insert(
                    card.id.clone(),
                    LoadFailure {
                        path,
                        revision: None,
                        error: err.to_string(),
                    },
                );
                false
            }
        }
    }

    /// Re-records the card's picture and thumbnail from its document.
    fn compile(&mut self, card_id: &str) -> bool {
        let Some(doc) = self.docs.get_mut(card_id) else {
            return false;
        };
        // Asset reloads keep the same source revision, so the stamp alone cannot tell.
        self.cache.invalidate(card_id);
        let picture = match self.cache.get_or_render(card_id, doc) {
            Ok(picture) => picture,
            Err(err) => {
                tracing::warn!(card = %card_id, %err, "artboard paint failed");
                self.pictures.remove(card_id);
                self.thumbnails.remove(card_id);
                return false;
            }
        };
        self.pictures.insert(card_id.to_string(), picture);
        match self.cache.get_or_raster(card_id, doc, self.thumbnail_scale) {
            Ok(image) => {
                self.thumbnails.insert(card_id.to_string(), image);
            }
            Err(err) => {
                tracing::warn!(card = %card_id, %err, "artboard thumbnail failed");
                self.thumbnails.remove(card_id);
            }
        }
        true
    }

    fn drop_artboard(&mut self, card_id: &str) {
        self.docs.remove(card_id);
        self.meta.remove(card_id);
        self.pictures.remove(card_id);
        self.thumbnails.remove(card_id);
        self.cache.invalidate(card_id);
    }

    /// Forgets every remembered load failure so the next board sync tries those files again.
    /// Returns whether there was anything to forget.
    pub fn forget_failures(&mut self) -> bool {
        let any = !self.failures.is_empty();
        self.failures.clear();
        any
    }

    fn forget_card(&mut self, card_id: &str) {
        self.drop_artboard(card_id);
        self.card_images.remove(card_id);
        self.image_paths.remove(card_id);
        self.failures.remove(card_id);
        if self.pinned_card.as_deref() == Some(card_id) {
            self.pinned_card = None;
        }
        if self
            .inline_editor
            .as_ref()
            .is_some_and(|e| e.artboard_id == card_id)
        {
            self.inline_editor = None;
            self.edit_base = None;
            self.preview_dirty = false;
        }
    }

    // -- inspection -------------------------------------------------------------------------------

    /// The innermost element under `artboard_pt` (CSS px) of a card's artboard.
    pub fn hit_test(&mut self, card_id: &str, artboard_pt: Point) -> Option<ElementHit> {
        if !self.ensure_doc(card_id) {
            return None;
        }
        let doc = self.docs.get_mut(card_id)?;
        doc.sync_source_map();
        canvas_html::hit_test(doc, artboard_pt.x, artboard_pt.y)
    }

    /// The element matching `selector` in a card's artboard (re-resolves a selection after
    /// its source changed).
    pub fn find_element(&mut self, card_id: &str, selector: &str) -> Option<ElementHit> {
        if !self.ensure_doc(card_id) {
            return None;
        }
        let doc = self.docs.get_mut(card_id)?;
        doc.sync_source_map();
        find_element_by_selector(doc, selector)
    }

    // -- inline text editing ----------------------------------------------------------------------

    /// Opens an inline text editor on `element`'s text run in a card's artboard. The document
    /// is first brought up to date with its file so the editor's byte spans index the source
    /// as it is on disk. Returns `false` when the element has no editable text.
    pub fn begin_inline_edit(&mut self, card_id: &str, element: &ElementHit) -> bool {
        if self.inline_editor.is_some() {
            self.cancel_inline_edit();
        }
        if !self.ensure_doc(card_id) {
            return false;
        }
        let Some(doc) = self.docs.get_mut(card_id) else {
            return false;
        };
        let Some(path) = doc.path.clone() else {
            return false;
        };
        let reloaded = match doc.reload_from_disk() {
            Ok(changed) => changed,
            Err(err) => {
                tracing::warn!(card = %card_id, %err, "cannot start inline edit");
                return false;
            }
        };
        doc.sync_source_map();
        let map = &doc.source_map;
        let source = map
            .find_by_selector(&element.selector)
            .filter(|el| el.tag == element.tag)
            .or_else(|| map.find_by_byte_span(element.byte_span))
            .filter(|el| el.editable_text);
        let editor = source.and_then(|source| {
            InlineTextEditor::from_element(card_id, &path, source, element.rect)
        });
        let base = doc.html.clone();
        if reloaded {
            self.update_meta_from_doc(card_id, Some(&path));
            self.compile(card_id);
        }
        let Some(editor) = editor else {
            return false;
        };
        self.edit_base = Some(base);
        self.inline_editor = Some(editor);
        self.preview_dirty = false;
        true
    }

    /// Runs `edit` on the open inline editor; returns `false` when none is open. The live
    /// preview is refreshed by the next [`Self::refresh_inline_preview`].
    pub fn edit_inline(&mut self, edit: impl FnOnce(&mut InlineTextEditor)) -> bool {
        let Some(editor) = self.inline_editor.as_mut() else {
            return false;
        };
        let before = editor.display_text();
        edit(editor);
        reset_caret_blink();
        if editor.display_text() != before {
            self.preview_dirty = true;
        }
        true
    }

    /// Whether the artboard preview lags behind the inline editor's text.
    pub fn inline_preview_dirty(&self) -> bool {
        self.preview_dirty
    }

    /// Re-lays out the edited artboard with the editor's live text (IME composition included)
    /// spliced in, so surrounding content reflows while typing. The file is not touched.
    /// Returns whether the picture changed.
    pub fn refresh_inline_preview(&mut self) -> bool {
        if !std::mem::take(&mut self.preview_dirty) {
            return false;
        }
        let (Some(editor), Some(base)) = (&self.inline_editor, &self.edit_base) else {
            return false;
        };
        let Ok(html) = editor.preview_html(base) else {
            return false;
        };
        let card_id = editor.artboard_id.clone();
        let selector = editor.selector.clone();
        let display_text = editor.display_text();
        let Some(doc) = self.docs.get_mut(&card_id) else {
            return false;
        };
        if doc.html == html {
            return false;
        }
        if let Err(html) = doc.update_text_in_place(&selector, &display_text, html, None, false)
            && doc.reload_html(html).is_err()
        {
            return false;
        }
        self.cache.invalidate(&card_id);
        match self.cache.get_or_render(&card_id, doc) {
            Ok(picture) => {
                self.pictures.insert(card_id.clone(), picture);
                // The stale thumbnail must not be blitted over the live preview.
                self.thumbnails.remove(&card_id);
                true
            }
            Err(err) => {
                tracing::warn!(card = %card_id, %err, "inline preview paint failed");
                false
            }
        }
    }

    /// Resolves the byte offset in the open inline editor's buffer closest to `artboard_pt`,
    /// using the exact same typography metrics as `canvas_render::draw_world_overlays`.
    fn inline_offset_at(
        editor: &InlineTextEditor,
        artboard_pt: Point,
        styles: Option<&BTreeMap<String, String>>,
    ) -> usize {
        let metrics = inline_editor_metrics(styles, editor.rect.h as f32, 1.0);
        let font = &metrics.font;
        let size = font.size();
        let text = &editor.buffer;
        let box_w = (editor.rect.w as f32).max(size);
        let lines = wrap_text_lines(text, font, box_w);
        let line_h = metrics.line_height;
        let row = (((artboard_pt.y - editor.rect.y) as f32 / line_h)
            .floor()
            .max(0.0) as usize)
            .min(lines.len().saturating_sub(1));
        let (start, end) = lines.get(row).copied().unwrap_or((0, text.len()));
        let line_w = measure(font, &text[start..end]);
        let max_line_w = lines
            .iter()
            .map(|&(s, e)| measure(font, &text[s..e]))
            .fold(0.0_f32, f32::max);
        let eff_w = box_w.max(max_line_w);
        let left_offset = match metrics.align {
            InlineTextAlign::Left => 0.0,
            InlineTextAlign::Center => (eff_w - line_w) * 0.5,
            InlineTextAlign::Right => eff_w - line_w,
        };
        let x = (artboard_pt.x - editor.rect.x) as f32 - left_offset;
        let mut best = start;
        let mut best_distance = x.abs();
        for (offset, ch) in text[start..end].char_indices() {
            let stop = start + offset + ch.len_utf8();
            let distance = (measure(font, &text[start..stop]) - x).abs();
            if distance < best_distance {
                best = stop;
                best_distance = distance;
            }
        }
        best
    }

    /// Moves the inline caret to the glyph nearest `artboard_pt`, matching the overlay's exact
    /// CSS-matched font, line height, and alignment. `extend` grows the selection. Returns `false`
    /// when no editor is open.
    pub fn place_inline_caret(
        &mut self,
        artboard_pt: Point,
        extend: bool,
        styles: Option<&BTreeMap<String, String>>,
    ) -> bool {
        let Some(editor) = self.inline_editor.as_mut() else {
            return false;
        };
        if editor.preedit.is_some() {
            editor.commit_preedit();
            self.preview_dirty = true;
        }
        let best = Self::inline_offset_at(editor, artboard_pt, styles);
        editor.set_cursor(best, extend);
        reset_caret_blink();
        true
    }

    /// Selects the word at `artboard_pt` inside the open inline editor (double-click).
    pub fn select_inline_word_at(
        &mut self,
        artboard_pt: Point,
        styles: Option<&BTreeMap<String, String>>,
    ) -> bool {
        let Some(editor) = self.inline_editor.as_mut() else {
            return false;
        };
        if editor.preedit.is_some() {
            editor.commit_preedit();
            self.preview_dirty = true;
        }
        let at = Self::inline_offset_at(editor, artboard_pt, styles);
        editor.select_word_at(at);
        reset_caret_blink();
        true
    }

    /// Commits the open inline edit (IME composition included): patches exactly the edited
    /// text span of the file on disk, marks `guard`, writes atomically, pushes an undo step and
    /// reloads the document. Returns `(card id, new revision)` when the file changed; `None`
    /// when no editor was open or the text is unchanged (the preview is then reverted).
    pub fn commit_inline_edit(
        &mut self,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<Option<(String, String)>, AppError> {
        let Some(mut editor) = self.inline_editor.take() else {
            return Ok(None);
        };
        self.edit_base = None;
        self.preview_dirty = false;
        editor.commit_preedit();
        let card_id = editor.artboard_id.clone();
        let path = editor.file_path.clone();
        let html = match std::fs::read_to_string(&path) {
            Ok(html) => html,
            Err(source) => {
                self.restore_from_disk(&card_id);
                return Err(AppError::Io { path, source });
            }
        };
        let result = match editor.commit(&html) {
            Ok(result) => result,
            Err(err) => {
                self.restore_from_disk(&card_id);
                return Err(err.into());
            }
        };
        if !result.changed {
            self.restore_from_disk(&card_id);
            return Ok(None);
        }
        let revision = self.write_source(&path, &html, &result.html, guard)?;
        self.evict_idle_docs();
        Ok(Some((card_id, revision)))
    }

    /// Closes the inline editor without writing and reverts the live preview.
    pub fn cancel_inline_edit(&mut self) {
        self.preview_dirty = false;
        let base = self.edit_base.take();
        let Some(editor) = self.inline_editor.take() else {
            return;
        };
        let card_id = editor.artboard_id;
        if let Some(doc) = self.docs.get_mut(&card_id) {
            if let Some(base) = base
                && doc.html != base
                && doc.reload_html(base).is_ok()
            {
                self.update_meta_from_doc(&card_id, None);
                self.compile(&card_id);
            } else {
                doc.sync_source_map();
            }
        }
        self.evict_idle_docs();
    }

    /// Brings a card's document back in line with its file (after a preview).
    fn restore_from_disk(&mut self, card_id: &str) {
        if let Some(doc) = self.docs.get_mut(card_id) {
            if doc.reload_from_disk().unwrap_or(false) {
                self.update_meta_from_doc(card_id, None);
                self.compile(card_id);
            } else {
                doc.sync_source_map();
            }
        }
        self.evict_idle_docs();
    }

    // -- structural / style patches ---------------------------------------------------------------

    /// Starts an undo group on a card's source: every patch until [`Self::end_undo_group`]
    /// undoes as one step (snapshotted before the first patch that changes the file).
    pub fn begin_undo_group(&mut self, card_id: &str) {
        let Some(path) = self.doc_path(card_id).map(Path::to_path_buf) else {
            return;
        };
        let before = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => match self.docs.get(card_id) {
                Some(doc) => doc.html.clone(),
                None => return,
            },
        };
        self.undo_group = Some(UndoGroup {
            path,
            before,
            pushed: false,
        });
    }

    /// Ends the undo group opened by [`Self::begin_undo_group`].
    pub fn end_undo_group(&mut self) {
        self.undo_group = None;
    }

    /// Applies a declarative patch (nudge, resize, font size, hide/show, bold/italic, delete…)
    /// to a card's source file: pushes undo, marks `guard`, writes atomically and reloads the
    /// document and its cached picture.
    ///
    /// Returns `(new revision, element)` where `element` is the patched element re-resolved in
    /// the reloaded document (for a delete: the element as it was). `None` when the patch
    /// changed nothing or the element cannot be resolved by selector afterwards.
    pub fn apply_patch(
        &mut self,
        card_id: &str,
        patch: &StylePatch,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<Option<(String, ElementHit)>, AppError> {
        if self
            .inline_editor
            .as_ref()
            .is_some_and(|e| e.artboard_id == card_id)
        {
            self.commit_inline_edit(guard)?;
        }
        let path = self
            .doc_path(card_id)
            .ok_or_else(|| AppError::NoArtboard(card_id.to_string()))?
            .to_path_buf();
        let _ = self.ensure_doc(card_id);
        let html = std::fs::read_to_string(&path).map_err(|source| AppError::Io {
            path: path.clone(),
            source,
        })?;
        let selector = patch.selector.clone();
        let before = selector
            .as_deref()
            .and_then(|selector| self.find_element(card_id, selector));
        let result = canvas_html::apply_patch(&html, patch)?;
        if !result.changed {
            return Ok(None);
        }
        let revision = self.write_source(&path, &html, &result.html, guard)?;
        let element = if patch.delete == Some(true) {
            before
        } else {
            selector
                .as_deref()
                .and_then(|selector| self.find_element(card_id, selector))
                .or(before)
        };
        Ok(element.map(|element| (revision, element)))
    }

    /// Undoes the last source edit of a card's file (writing the restored HTML atomically).
    /// Returns `false` with nothing to undo.
    pub fn undo_html(
        &mut self,
        card_id: &str,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<bool, AppError> {
        self.step_history(card_id, guard, true)
    }

    /// Redoes the last undone source edit of a card's file. Returns `false` with nothing to
    /// redo.
    pub fn redo_html(
        &mut self,
        card_id: &str,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<bool, AppError> {
        self.step_history(card_id, guard, false)
    }

    fn step_history(
        &mut self,
        card_id: &str,
        guard: Option<&SelfWriteGuard>,
        undo: bool,
    ) -> Result<bool, AppError> {
        if self
            .inline_editor
            .as_ref()
            .is_some_and(|e| e.artboard_id == card_id)
        {
            self.cancel_inline_edit();
        }
        if !self.ensure_doc(card_id) {
            return Ok(false);
        }
        let Some(doc) = self.docs.get(card_id) else {
            return Ok(false);
        };
        let Some(path) = doc.path.clone() else {
            return Ok(false);
        };
        let current = std::fs::read_to_string(&path).unwrap_or_else(|_| doc.html.clone());
        let Some(history) = self.history.get_mut(&path) else {
            return Ok(false);
        };
        let target = if undo {
            history.undo(&current)
        } else {
            history.redo(&current)
        };
        let Some(target) = target else {
            return Ok(false);
        };
        self.write_file(&path, &target, guard)?;
        Ok(true)
    }

    /// Records undo, then writes `after` over `path` (whose text was `before`).
    fn write_source(
        &mut self,
        path: &Path,
        before: &str,
        after: &str,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<String, AppError> {
        let history = self
            .history
            .entry(path.to_path_buf())
            .or_insert_with(|| History::new(HTML_HISTORY_CAPACITY));
        match &mut self.undo_group {
            Some(group) if group.path == path => {
                if !group.pushed {
                    history.push(group.before.clone());
                    group.pushed = true;
                }
            }
            _ => history.push(before.to_string()),
        }
        self.write_file(path, after, guard)
    }

    /// Marks `guard`, writes atomically, remembers the write (to skip its echo) and reloads
    /// every document backed by `path`.
    fn write_file(
        &mut self,
        path: &Path,
        content: &str,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<String, AppError> {
        if let Some(guard) = guard {
            guard.mark_self_write(path, content.as_bytes());
        }
        let revision = canvas_html::write_atomic(path, content)?;
        self.self_writes
            .retain(|_, (_, at)| at.elapsed() < SELF_WRITE_ECHO);
        self.self_writes
            .insert(path.to_path_buf(), (revision.clone(), Instant::now()));
        let mut ids: Vec<String> = self
            .meta
            .iter()
            .filter(|(_, meta)| meta.path == path)
            .map(|(id, _)| id.clone())
            .collect();
        for (id, doc) in &self.docs {
            if doc.path.as_deref() == Some(path) && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids.sort_by_key(|id| !self.docs.contains_key(id));
        for id in ids {
            if self.docs.contains_key(&id) {
                let reloaded = self
                    .docs
                    .get_mut(&id)
                    .map(|doc| {
                        let changed = doc.reload_from_disk()?;
                        // Always synchronize `source_map` even when `revision` already matched
                        // disk after a live in-place preview edit (which skipped re-parsing it).
                        doc.sync_source_map();
                        Ok::<bool, canvas_html::HtmlError>(changed)
                    })
                    .transpose()?
                    .unwrap_or(false);
                let meta_stale = self.meta.get(&id).is_some_and(|m| m.revision != revision);
                let missing_thumb = !self.thumbnails.contains_key(&id);
                if reloaded || meta_stale {
                    self.update_meta_from_doc(&id, Some(path));
                }
                if reloaded || missing_thumb {
                    self.compile(&id);
                }
            } else if let Some(viewport) = self.meta.get(&id).map(|m| m.viewport) {
                let doc = ArtboardDoc::from_file(path, viewport, DOC_SCALE)?;
                self.docs.insert(id.clone(), doc);
                self.update_meta_from_doc(&id, Some(path));
                self.compile(&id);
                self.evict_idle_docs();
            }
        }
        Ok(revision)
    }

    // -- export -----------------------------------------------------------------------------------

    /// Exports every artboard on `board` as one vector PDF page each, ordered by
    /// [`deck_order`], using [`canvas_render::PdfCompression::Original`], and returns the page
    /// count.
    pub fn export_deck_pdf(&mut self, board: &Board, out_path: &Path) -> Result<usize, AppError> {
        self.export_deck_pdf_with(
            board,
            None,
            out_path,
            canvas_render::PdfCompression::Original,
        )
    }

    /// Exports all artboards on `board` (or only `card_ids` when non-empty) as one vector PDF
    /// page each using `compression`, and returns the page count.
    pub fn export_deck_pdf_with(
        &mut self,
        board: &Board,
        card_ids: Option<&[String]>,
        out_path: &Path,
        compression: canvas_render::PdfCompression,
    ) -> Result<usize, AppError> {
        if let Some(base) = self.workspace_dir.clone() {
            let missing: Vec<&Card> = board
                .cards
                .iter()
                .filter(|c| c.kind == CardKind::Artboard && !self.pictures.contains_key(&c.id))
                .collect();
            for card in missing {
                self.sync_artboard(card, &base);
            }
        }
        let order: Vec<String> = match card_ids {
            Some(ids) if !ids.is_empty() => ids.to_vec(),
            _ => deck_order(board),
        };
        let mut pages: Vec<(Picture, [u32; 2])> = Vec::with_capacity(order.len());
        let mut title = String::new();
        for id in &order {
            let Some(picture) = self.pictures.get(id) else {
                continue;
            };
            let viewport = self
                .meta
                .get(id)
                .map(|m| m.viewport)
                .or_else(|| board.card(id).map(Card::viewport_or_default))
                .unwrap_or(canvas_html::DEFAULT_VIEWPORT);
            if pages.is_empty() {
                title = self
                    .docs
                    .get(id)
                    .and_then(ArtboardDoc::title)
                    .or_else(|| self.meta.get(id).and_then(|m| m.title.clone()))
                    .or_else(|| board.card(id).and_then(|c| c.title.clone()))
                    .unwrap_or_default();
            }
            pages.push((picture.clone(), viewport));
        }
        if pages.is_empty() {
            return Err(RenderError::EmptyDeck.into());
        }
        canvas_render::export::export_pictures_pdf_with(&pages, out_path, &title, compression)?;
        Ok(pages.len())
    }
}

/// Artboard card ids in deck order: by `card.order` (unordered cards last), then top to
/// bottom, then left to right.
pub fn deck_order(board: &Board) -> Vec<String> {
    let mut cards: Vec<&Card> = board
        .cards
        .iter()
        .filter(|c| c.kind == CardKind::Artboard)
        .collect();
    cards.sort_by(|a, b| {
        a.order
            .unwrap_or(u32::MAX)
            .cmp(&b.order.unwrap_or(u32::MAX))
            .then(a.y.total_cmp(&b.y))
            .then(a.x.total_cmp(&b.x))
    });
    cards.into_iter().map(|c| c.id.clone()).collect()
}

/// Resolves a card's `htmlPath` / `image`: `~/` expands to the home folder, `file://` is
/// stripped, relative paths join `base`, and existing files are canonicalised. Remote
/// (`http(s):`) and `data:` URLs give `None`.
pub fn resolve_source_path(raw: &str, base: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.starts_with("http://")
        || raw.starts_with("https://")
        || raw.starts_with("data:")
    {
        return None;
    }
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let path = match raw.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(raw),
    };
    let path = if path.is_relative() {
        base.join(path)
    } else {
        path
    };
    Some(canonical(&path))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `A+` / `A-`: the next font size up or down from a CSS `font-size` value (`px`, `em`/`rem`
/// at 16 px, or a bare number; 16 px when unknown), about 10% per step and at least 1 px,
/// never below 6 px. Returns a CSS value like `"48px"`.
pub fn stepped_font_size(current: Option<&str>, larger: bool) -> String {
    let size = current.and_then(parse_css_px).unwrap_or(16.0);
    let next = if larger {
        (size * 1.1).round().max(size.floor() + 1.0)
    } else {
        (size / 1.1).round().min(size.ceil() - 1.0).max(6.0)
    };
    format!("{next}px")
}

/// A CSS length in px (`86px`, `1.5rem`, `2em`, `24`).
pub fn parse_css_px(value: &str) -> Option<f32> {
    let value = value.trim();
    let (number, unit) = if let Some(n) = value.strip_suffix("px") {
        (n, 1.0)
    } else if let Some(n) = value.strip_suffix("rem") {
        (n, 16.0)
    } else if let Some(n) = value.strip_suffix("em") {
        (n, 16.0)
    } else {
        (value, 1.0)
    };
    let px = number.trim().parse::<f32>().ok()? * unit;
    (px.is_finite() && px > 0.0).then_some(px)
}

fn measure(font: &Font, s: &str) -> f32 {
    if s.is_empty() {
        0.0
    } else {
        font.measure_str(s, None).0
    }
}

/// Greedy word wrap matching the inline-editor overlay: byte ranges of each line of `text`
/// within `max_w` (hard breaks on `\n`, character breaks for words wider than a line).
pub fn wrap_text_lines(text: &str, font: &Font, max_w: f32) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut para_start = 0;
    let mut buf = [0u8; 4];
    for para in text.split('\n') {
        let para_end = para_start + para.len();
        let mut line_start = para_start;
        let mut break_at: Option<usize> = None;
        let mut line_w = 0.0_f32;
        let mut word_w = 0.0_f32;
        for (offset, ch) in para.char_indices() {
            let at = para_start + offset;
            let next = at + ch.len_utf8();
            let cw = measure(font, ch.encode_utf8(&mut buf));
            if ch.is_whitespace() {
                line_w += cw;
                word_w = 0.0;
                break_at = Some(next);
                continue;
            }
            if line_w + cw > max_w {
                match break_at {
                    Some(b) if b > line_start => {
                        lines.push((line_start, b));
                        line_start = b;
                        line_w = word_w;
                    }
                    _ if at > line_start => {
                        lines.push((line_start, at));
                        line_start = at;
                        line_w = 0.0;
                        word_w = 0.0;
                    }
                    _ => {}
                }
                break_at = None;
            }
            line_w += cw;
            word_w += cw;
        }
        lines.push((line_start, para_end));
        para_start = para_end + 1;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvas_model::Rect;

    const SLIDES: [&str; 4] = [
        "01-cover.html",
        "02-overview.html",
        "03-agents.html",
        "04-features.html",
    ];

    fn deck_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck")
    }

    struct TempDeck(PathBuf);

    impl TempDeck {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "canvas-app-edit-mode-test-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            for entry in std::fs::read_dir(deck_dir()).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
                }
            }
            Self(std::fs::canonicalize(&dir).unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDeck {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn deck_board(dir: &Path) -> Board {
        Board {
            cards: SLIDES
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let mut card = Card::new(
                        CardKind::Artboard,
                        Rect::new(i as f64 * 520.0, 0.0, 480.0, 270.0),
                    );
                    card.id = format!("slide-{}", i + 1);
                    card.html_path = Some(dir.join(name).to_string_lossy().into_owned());
                    card.viewport = Some([1920, 1080]);
                    card.order = Some(i as u32 + 1);
                    card
                })
                .collect(),
            edges: Vec::new(),
            ..Board::default()
        }
    }

    #[test]
    fn lru_eviction_keeps_pictures_thumbnails_and_skips_resync() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();
        manager.set_max_live_docs(2);

        assert_eq!(manager.sync_board_cards(&board, &dir), 4);
        assert_eq!(manager.doc_count(), 2);
        assert_eq!(manager.pictures().len(), 4);
        assert_eq!(manager.thumbnails().len(), 4);
        assert!(manager.doc("slide-1").is_none());
        assert!(manager.doc("slide-2").is_none());
        assert!(manager.doc("slide-3").is_some());
        assert!(manager.doc("slide-4").is_some());
        // Metadata still knows the path of evicted slides.
        assert!(manager.doc_path("slide-1").is_some());
        assert!(manager.doc_path("slide-2").is_some());

        // Subsequent sync does not reload evicted slides.
        assert_eq!(manager.sync_board_cards(&board, &dir), 0);
        assert_eq!(manager.doc_count(), 2);
        assert!(manager.doc("slide-1").is_none());
    }

    #[test]
    fn pinned_artboard_is_never_evicted() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();
        manager.set_max_live_docs(2);
        manager.set_pinned_artboard(Some("slide-1"));

        assert_eq!(manager.sync_board_cards(&board, &dir), 4);
        assert_eq!(manager.doc_count(), 2);
        assert!(manager.doc("slide-1").is_some(), "pinned slide stays live");
        assert!(
            manager.doc("slide-4").is_some(),
            "most recent slide stays live"
        );
        assert!(manager.doc("slide-2").is_none());
        assert!(manager.doc("slide-3").is_none());
        assert_eq!(manager.pictures().len(), 4);
        assert_eq!(manager.thumbnails().len(), 4);

        // Unpinning allows eviction of the previously pinned oldest slide when cap shrinks.
        manager.set_pinned_artboard(None);
        manager.set_max_live_docs(1);
        assert_eq!(manager.doc_count(), 1);
        assert!(manager.doc("slide-1").is_none());
        assert!(manager.doc("slide-4").is_some());
    }

    #[test]
    fn find_element_and_hit_test_lazily_reload_evicted_slides() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();
        manager.set_max_live_docs(2);
        manager.sync_board_cards(&board, &dir);

        assert!(manager.doc("slide-1").is_none());
        assert!(manager.doc("slide-2").is_none());

        let title = manager
            .find_element("slide-1", ".hero-title")
            .expect("evicted slide-1 lazily reloads for find_element");
        assert!(manager.doc("slide-1").is_some());
        assert_eq!(manager.doc_count(), 2);

        // Hit-test an evicted slide ("slide-2") near the center of the slide.
        let hit = manager
            .hit_test("slide-2", Point::new(400.0, 200.0))
            .expect("evicted slide-2 lazily reloads for hit_test");
        assert!(hit.rect.w > 0.0 && hit.rect.h > 0.0);
        assert!(manager.doc("slide-2").is_some());
        assert_eq!(manager.doc_count(), 2);

        // Hit-test the reloaded slide-1 directly on its title.
        let center = Point::new(
            title.rect.x + title.rect.w / 2.0,
            title.rect.y + title.rect.h / 2.0,
        );
        let title_hit = manager
            .hit_test("slide-1", center)
            .expect("hit_test on slide-1 title");
        assert!(title_hit.rect.w > 0.0);
        assert_eq!(manager.doc_count(), 2);
    }

    #[test]
    fn reload_path_on_shared_stylesheet_refreshes_evicted_slides() {
        let deck = TempDeck::new();
        let board = deck_board(&deck.0);
        let mut manager = ArtboardManager::new();
        manager.set_max_live_docs(2);
        assert_eq!(manager.sync_board_cards(&board, &deck.0), 4);
        assert_eq!(manager.doc_count(), 2);
        assert!(manager.doc("slide-1").is_none());
        assert!(manager.doc("slide-2").is_none());

        // Count slides whose metadata records a dependency on tokens.css (all 4).
        let tokens = deck.path("tokens.css");
        let linked = manager
            .meta
            .values()
            .filter(|m| m.loaded_assets.contains(&tokens))
            .count();
        assert_eq!(linked, 4, "all 4 slides link tokens.css");

        let css = std::fs::read_to_string(&tokens).unwrap();
        std::fs::write(
            &tokens,
            format!("{css}\n.slide {{ outline: 1px solid red; }}\n"),
        )
        .unwrap();

        let refreshed = manager.reload_path(&tokens, &board);
        assert_eq!(refreshed, linked);
        assert_eq!(manager.doc_count(), 2);
        assert_eq!(manager.pictures().len(), 4);
        assert_eq!(manager.thumbnails().len(), 4);

        // Also verify external edits to an evicted slide's own HTML file refresh it.
        let evicted_id = board
            .cards
            .iter()
            .find(|c| manager.doc(&c.id).is_none())
            .expect("at least one slide is evicted")
            .id
            .clone();
        let evicted_path = manager.doc_path(&evicted_id).unwrap().to_path_buf();
        let html = std::fs::read_to_string(&evicted_path).unwrap();
        let prev_rev = manager.meta.get(&evicted_id).unwrap().revision.clone();
        std::fs::write(
            &evicted_path,
            html.replacen("</body>", "<p>updated</p></body>", 1),
        )
        .unwrap();
        assert_eq!(manager.reload_path(&evicted_path, &board), 1);
        assert_ne!(manager.meta.get(&evicted_id).unwrap().revision, prev_rev);
        assert_eq!(manager.doc_count(), 2);
    }

    #[test]
    fn export_deck_pdf_uses_cached_pictures_when_docs_evicted() {
        let dir = deck_dir();
        let board = deck_board(&dir);
        let mut manager = ArtboardManager::new();
        manager.set_max_live_docs(2);
        manager.sync_board_cards(&board, &dir);
        assert_eq!(manager.doc_count(), 2);
        assert_eq!(manager.pictures().len(), 4);

        let out = std::env::temp_dir().join(format!(
            "canvas-app-evicted-deck-{}.pdf",
            uuid::Uuid::new_v4()
        ));
        let pages = manager.export_deck_pdf(&board, &out).unwrap();
        assert_eq!(pages, 4);
        assert_eq!(
            manager.doc_count(),
            2,
            "exporting PDF should not reload evicted ArtboardDocs"
        );
        let bytes = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert!(bytes.starts_with(b"%PDF"));
        assert!(bytes.len() > 1024);
    }
}
