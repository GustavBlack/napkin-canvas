//! The document worker pool: a small sharded pool of dedicated OS threads that own every live
//! Blitz [`ArtboardDoc`] (they are `!Send`/`!Sync`), keep them hot between requests and serve
//! inspect / tree / patch / screenshot / PDF commands sent over Tokio channels.
//!
//! Docs are sharded deterministically by canonical path and cached by `(canonical path, viewport)`.
//! Every access re-reads the file and compares its SHA-256 with the cached document's revision, so
//! an edit by any agent, editor or the person is picked up even without a watcher;
//! [`DocWorkerHandle::invalidate`] additionally drops documents and cached PNG shots whose
//! stylesheets, images or fonts changed.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::prelude::{BASE64_STANDARD, Engine as _};
use canvas_html::{
    ArtboardDoc, HtmlError, NetFailure, OverflowIssue, SourceMap, StylePatch, apply_patch,
    artboard_tree, content_revision, diagnose_overflows, find_element_by_selector, hit_test,
    hit_test_stack, inspect_elements, write_atomic,
};
use canvas_model::{ByteSpan, ElementHit, Rect};
use canvas_render::export::{PdfCompression, export_deck_pdf_with, render_artboard_png};
use canvas_watch::SelfWriteGuard;
use serde::Serialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::ServerError;

/// Most documents kept loaded across the worker pool; the least recently used one is dropped beyond this.
pub const MAX_CACHED_DOCS: usize = 48;
/// Most encoded PNG screenshots cached per worker shard.
pub const MAX_CACHED_SHOTS: usize = 32;
/// Elements returned by `inspect` when the caller narrows the question (a selector or a
/// point) and gives no limit.
pub const DEFAULT_INSPECT_LIMIT: usize = 200;
/// Elements returned when the caller asks for the whole artboard and gives no limit. A page
/// has a hundred or more, each a few hundred bytes; an agent that wants them all says so.
pub const DEFAULT_INSPECT_ALL_LIMIT: usize = 40;
/// Most elements one `inspect` returns.
pub const MAX_INSPECT_LIMIT: usize = 500;
/// Smallest and largest screenshot pixel scale.
pub const MIN_SHOT_SCALE: f32 = 0.1;
pub const MAX_SHOT_SCALE: f32 = 4.0;
/// Most documents a `warm` request preloads.
pub const MAX_WARM_DOCS: usize = 16;

const CHANNEL_CAPACITY: usize = 256;

type Reply<T> = oneshot::Sender<Result<T, ServerError>>;

/// What `inspect` found in one artboard.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectOutput {
    /// Canonical source file.
    pub file: String,
    /// SHA-256 of the file: pass it to `artboard.patch` as `revision`.
    pub revision: String,
    pub viewport: [u32; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// With a point: the element best suited for selection under it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit: Option<ElementHit>,
    pub elements: Vec<ElementHit>,
    /// Matching elements before `limit` was applied.
    pub total: usize,
    pub truncated: bool,
    /// When `truncated`: how to get the rest, or less.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub overflows: Vec<OverflowIssue>,
    pub net_failures: Vec<NetFailure>,
}

/// Compact indented DOM hierarchy and diagnostic counts for one artboard.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeOutput {
    pub file: String,
    pub revision: String,
    pub viewport: [u32; 2],
    pub tree: String,
    pub overflows: usize,
    pub net_failures: usize,
}

/// Outcome of a surgical patch.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchOutput {
    pub file: String,
    /// False when the patch left the file byte-identical (nothing was written).
    pub changed: bool,
    /// The file's revision after the patch.
    pub revision: String,
    pub previous_revision: String,
    /// Bytes of the old file that were replaced.
    pub old_span: ByteSpan,
    /// Bytes of the new file holding the replacement.
    pub new_span: ByteSpan,
    /// 1-based line of the change in the new file.
    pub line: usize,
    pub deleted: bool,
    /// The patched element as laid out after the change (absent once deleted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element: Option<ElementHit>,
}

/// A native PNG screenshot of an artboard (or one element of it).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotOutput {
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub revision: String,
    pub scale: f32,
    pub viewport: [u32; 2],
    /// Cropped region in artboard CSS px, when a selector was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    pub render_ms: f64,
    pub overflows: Vec<OverflowIssue>,
    pub net_failures: Vec<NetFailure>,
    pub cached: bool,
}

/// A written multi-page PDF.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfOutput {
    pub path: String,
    pub pages: usize,
    pub bytes: u64,
    pub compression: String,
    pub render_ms: f64,
}

/// A command for the worker thread. Build them through [`DocWorkerHandle`].
pub enum WorkerCmd {
    Inspect {
        path: PathBuf,
        viewport: [u32; 2],
        selector: Option<String>,
        point: Option<(f64, f64)>,
        limit: Option<usize>,
        reply: Reply<InspectOutput>,
    },
    Tree {
        path: PathBuf,
        viewport: [u32; 2],
        max_depth: Option<usize>,
        reply: Reply<TreeOutput>,
    },
    Element {
        path: PathBuf,
        viewport: [u32; 2],
        selector: String,
        reply: Reply<Option<ElementHit>>,
    },
    Patch {
        path: PathBuf,
        viewport: [u32; 2],
        patch: Box<StylePatch>,
        expected_revision: Option<String>,
        guard: Option<SelfWriteGuard>,
        reply: Reply<PatchOutput>,
    },
    Shot {
        path: PathBuf,
        viewport: [u32; 2],
        selector: Option<String>,
        scale: f32,
        reply: Reply<ShotOutput>,
    },
    ExportPdf {
        items: Vec<(PathBuf, [u32; 2])>,
        out_path: PathBuf,
        compression: PdfCompression,
        reply: Reply<PdfOutput>,
    },
    /// Preloads documents so the first inspect / shot is already hot.
    Warm {
        items: Vec<(PathBuf, [u32; 2])>,
    },
    /// Drops every document backed by, or depending on, this file.
    Invalidate {
        path: PathBuf,
    },
    InvalidateAll,
    /// Reports how many documents are loaded.
    Stats {
        reply: oneshot::Sender<usize>,
    },
    Shutdown,
}

impl fmt::Debug for WorkerCmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Inspect { .. } => "Inspect",
            Self::Tree { .. } => "Tree",
            Self::Element { .. } => "Element",
            Self::Patch { .. } => "Patch",
            Self::Shot { .. } => "Shot",
            Self::ExportPdf { .. } => "ExportPdf",
            Self::Warm { .. } => "Warm",
            Self::Invalidate { .. } => "Invalidate",
            Self::InvalidateAll => "InvalidateAll",
            Self::Stats { .. } => "Stats",
            Self::Shutdown => "Shutdown",
        };
        f.write_str(name)
    }
}

/// Cloneable, `Send + Sync` handle to the sharded worker pool.
#[derive(Debug, Clone)]
pub struct DocWorkerHandle {
    shards: Vec<mpsc::Sender<WorkerCmd>>,
}

fn stopped() -> ServerError {
    ServerError::internal("The document worker has stopped")
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

impl DocWorkerHandle {
    /// The raw command channel of shard 0.
    pub fn sender(&self) -> &mpsc::Sender<WorkerCmd> {
        &self.shards[0]
    }

    /// Number of worker shards in the pool.
    pub fn shard_count(&self) -> usize {
        self.shards.len()
    }

    /// Deterministic shard index for `path` (FNV-1a 64-bit of the canonical path bytes).
    pub fn shard_index(&self, path: &Path) -> usize {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let hash = fnv1a_64(canonical.as_os_str().as_encoded_bytes());
        (hash as usize) % self.shards.len()
    }

    async fn request_on<T>(
        &self,
        shard: usize,
        make: impl FnOnce(Reply<T>) -> WorkerCmd,
    ) -> Result<T, ServerError> {
        let (reply, answer) = oneshot::channel();
        self.shards[shard]
            .send(make(reply))
            .await
            .map_err(|_| stopped())?;
        answer.await.map_err(|_| stopped())?
    }

    /// Elements of the artboard at `path`: all of them, those matching `selector`, or the stack
    /// under `point` (artboard CSS px), at most `limit`.
    pub async fn inspect(
        &self,
        path: PathBuf,
        viewport: [u32; 2],
        selector: Option<String>,
        point: Option<(f64, f64)>,
        limit: Option<usize>,
    ) -> Result<InspectOutput, ServerError> {
        let shard = self.shard_index(&path);
        self.request_on(shard, |reply| WorkerCmd::Inspect {
            path,
            viewport,
            selector,
            point,
            limit,
            reply,
        })
        .await
    }

    /// Compact indented DOM hierarchy for the artboard at `path`.
    pub async fn tree(
        &self,
        path: PathBuf,
        viewport: [u32; 2],
        max_depth: Option<usize>,
    ) -> Result<TreeOutput, ServerError> {
        let shard = self.shard_index(&path);
        self.request_on(shard, |reply| WorkerCmd::Tree {
            path,
            viewport,
            max_depth,
            reply,
        })
        .await
    }

    /// The laid-out element matching `selector`, if any.
    pub async fn element(
        &self,
        path: PathBuf,
        viewport: [u32; 2],
        selector: String,
    ) -> Result<Option<ElementHit>, ServerError> {
        let shard = self.shard_index(&path);
        self.request_on(shard, |reply| WorkerCmd::Element {
            path,
            viewport,
            selector,
            reply,
        })
        .await
    }

    /// Applies `patch` to the file as a minimal byte-span diff. Refuses with 409 when
    /// `expected_revision` is stale. Marks `guard` before the atomic write so the workspace
    /// watcher does not echo our own change.
    pub async fn patch(
        &self,
        path: PathBuf,
        viewport: [u32; 2],
        patch: StylePatch,
        expected_revision: Option<String>,
        guard: Option<SelfWriteGuard>,
    ) -> Result<PatchOutput, ServerError> {
        let shard = self.shard_index(&path);
        self.request_on(shard, |reply| WorkerCmd::Patch {
            path,
            viewport,
            patch: Box::new(patch),
            expected_revision,
            guard,
            reply,
        })
        .await
    }

    /// Native PNG of the artboard, cropped to `selector` when given.
    pub async fn shot(
        &self,
        path: PathBuf,
        viewport: [u32; 2],
        selector: Option<String>,
        scale: f32,
    ) -> Result<ShotOutput, ServerError> {
        let shard = self.shard_index(&path);
        self.request_on(shard, |reply| WorkerCmd::Shot {
            path,
            viewport,
            selector,
            scale,
            reply,
        })
        .await
    }

    /// One vector PDF page per item, in order, using [`PdfCompression::Original`].
    pub async fn export_pdf(
        &self,
        items: Vec<(PathBuf, [u32; 2])>,
        out_path: PathBuf,
    ) -> Result<PdfOutput, ServerError> {
        self.export_pdf_with(items, out_path, PdfCompression::Original)
            .await
    }

    /// One vector PDF page per item, in order, using `compression`.
    pub async fn export_pdf_with(
        &self,
        items: Vec<(PathBuf, [u32; 2])>,
        out_path: PathBuf,
        compression: PdfCompression,
    ) -> Result<PdfOutput, ServerError> {
        self.request_on(0, |reply| WorkerCmd::ExportPdf {
            items,
            out_path,
            compression,
            reply,
        })
        .await
    }

    /// Preloads up to [`MAX_WARM_DOCS`] documents across shards in the background.
    pub async fn warm(&self, items: Vec<(PathBuf, [u32; 2])>) {
        let mut batches: Vec<Vec<(PathBuf, [u32; 2])>> = vec![Vec::new(); self.shards.len()];
        for (path, viewport) in items.into_iter().take(MAX_WARM_DOCS) {
            let shard = self.shard_index(&path);
            batches[shard].push((path, viewport));
        }
        for (tx, batch) in self.shards.iter().zip(batches) {
            if !batch.is_empty() {
                let _ = tx.send(WorkerCmd::Warm { items: batch }).await;
            }
        }
    }

    /// Drops every cached document and shot backed by or depending on `path`.
    pub async fn invalidate(&self, path: PathBuf) {
        for tx in &self.shards {
            let _ = tx.send(WorkerCmd::Invalidate { path: path.clone() }).await;
        }
    }

    pub async fn invalidate_all(&self) {
        for tx in &self.shards {
            let _ = tx.send(WorkerCmd::InvalidateAll).await;
        }
    }

    /// Total number of loaded documents across all worker shards.
    pub async fn cached_docs(&self) -> Result<usize, ServerError> {
        let mut answers = Vec::with_capacity(self.shards.len());
        for tx in &self.shards {
            let (reply, answer) = oneshot::channel();
            tx.send(WorkerCmd::Stats { reply })
                .await
                .map_err(|_| stopped())?;
            answers.push(answer);
        }
        let mut total = 0;
        for answer in answers {
            total += answer.await.map_err(|_| stopped())?;
        }
        Ok(total)
    }

    /// Stops all worker threads after the commands already queued.
    pub async fn shutdown(&self) {
        for tx in &self.shards {
            let _ = tx.send(WorkerCmd::Shutdown).await;
        }
    }
}

type DocKey = (PathBuf, [u32; 2]);
type ShotKey = (PathBuf, [u32; 2], u32, Option<[u64; 4]>, String);

struct CachedDoc {
    doc: ArtboardDoc,
    last_used: u64,
}

struct CachedShot {
    png_base64: String,
    width: u32,
    height: u32,
    overflows: Vec<OverflowIssue>,
    net_failures: Vec<NetFailure>,
    last_used: u64,
}

/// One worker shard's state; lives only on its own thread.
pub struct DocWorker {
    docs: HashMap<DocKey, CachedDoc>,
    shot_cache: HashMap<ShotKey, CachedShot>,
    clock: u64,
    max_docs: usize,
}

impl DocWorker {
    /// Starts the sharded worker pool and returns its handle. Threads exit on
    /// [`DocWorkerHandle::shutdown`] or once every handle is dropped.
    pub fn spawn() -> std::io::Result<DocWorkerHandle> {
        let count = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(2)
            .clamp(2, 4);
        let max_docs = (MAX_CACHED_DOCS / count).max(12);
        let mut shards = Vec::with_capacity(count);
        for index in 0..count {
            let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
            std::thread::Builder::new()
                .name(format!("canvas-doc-worker-{index}"))
                .spawn(move || {
                    DocWorker {
                        docs: HashMap::new(),
                        shot_cache: HashMap::new(),
                        clock: 0,
                        max_docs,
                    }
                    .run(rx)
                })?;
            shards.push(tx);
        }
        Ok(DocWorkerHandle { shards })
    }

    fn run(mut self, mut rx: mpsc::Receiver<WorkerCmd>) {
        tracing::debug!("document worker started");
        while let Some(command) = rx.blocking_recv() {
            match command {
                WorkerCmd::Inspect {
                    path,
                    viewport,
                    selector,
                    point,
                    limit,
                    reply,
                } => {
                    if reply.is_closed() {
                        continue;
                    }
                    let result = self.guarded(&[&path], |worker| {
                        worker.inspect(&path, viewport, selector.as_deref(), point, limit)
                    });
                    let _ = reply.send(result);
                }
                WorkerCmd::Tree {
                    path,
                    viewport,
                    max_depth,
                    reply,
                } => {
                    if reply.is_closed() {
                        continue;
                    }
                    let result =
                        self.guarded(&[&path], |worker| worker.tree(&path, viewport, max_depth));
                    let _ = reply.send(result);
                }
                WorkerCmd::Element {
                    path,
                    viewport,
                    selector,
                    reply,
                } => {
                    if reply.is_closed() {
                        continue;
                    }
                    let result = self.guarded(&[&path], |worker| {
                        let doc = worker.doc(&path, viewport)?;
                        Ok(find_element_by_selector(doc, &selector))
                    });
                    let _ = reply.send(result);
                }
                WorkerCmd::Patch {
                    path,
                    viewport,
                    patch,
                    expected_revision,
                    guard,
                    reply,
                } => {
                    // A patch writes to disk, so it runs even if the caller went away.
                    let result = self.guarded(&[&path], |worker| {
                        worker.patch(
                            &path,
                            viewport,
                            &patch,
                            expected_revision.as_deref(),
                            guard.as_ref(),
                        )
                    });
                    let _ = reply.send(result);
                }
                WorkerCmd::Shot {
                    path,
                    viewport,
                    selector,
                    scale,
                    reply,
                } => {
                    if reply.is_closed() {
                        continue;
                    }
                    let result = self.guarded(&[&path], |worker| {
                        worker.shot(&path, viewport, selector.as_deref(), scale)
                    });
                    let _ = reply.send(result);
                }
                WorkerCmd::ExportPdf {
                    items,
                    out_path,
                    compression,
                    reply,
                } => {
                    let paths: Vec<&Path> = items.iter().map(|(p, _)| p.as_path()).collect();
                    let result = self.guarded(&paths, |worker| {
                        worker.export_pdf(&items, &out_path, compression)
                    });
                    let _ = reply.send(result);
                }
                WorkerCmd::Warm { items } => {
                    for (path, viewport) in items.into_iter().take(MAX_WARM_DOCS) {
                        let result = self
                            .guarded(&[&path], |worker| worker.doc(&path, viewport).map(|_| ()));
                        if let Err(error) = result {
                            tracing::debug!(path = %path.display(), %error, "warm-up skipped");
                        }
                    }
                }
                WorkerCmd::Invalidate { path } => self.invalidate(&path),
                WorkerCmd::InvalidateAll => self.invalidate_all(),
                WorkerCmd::Stats { reply } => {
                    let _ = reply.send(self.docs.len());
                }
                WorkerCmd::Shutdown => break,
            }
        }
        tracing::debug!("document worker stopped");
    }

    /// Runs `work`, turning a panic inside Blitz or Skia into a 500 and dropping the documents
    /// involved, so one broken page never takes the worker down.
    fn guarded<T>(
        &mut self,
        paths: &[&Path],
        work: impl FnOnce(&mut Self) -> Result<T, ServerError>,
    ) -> Result<T, ServerError> {
        match catch_unwind(AssertUnwindSafe(|| work(self))) {
            Ok(result) => result,
            Err(panic) => {
                let message = panic
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_string());
                for path in paths {
                    self.invalidate(path);
                }
                let files: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                tracing::error!(files = ?files, %message, "document worker caught a panic");
                Err(ServerError::internal(format!(
                    "The renderer crashed on {}: {message}",
                    files.join(", ")
                )))
            }
        }
    }

    fn invalidate(&mut self, path: &Path) {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut removed_files: HashSet<PathBuf> = HashSet::new();
        self.docs.retain(|(file, _), cached| {
            let drop_doc = *file == canonical
                || *file == path
                || cached
                    .doc
                    .loaded_assets
                    .iter()
                    .any(|asset| *asset == canonical || asset == path);
            if drop_doc {
                removed_files.insert(file.clone());
            }
            !drop_doc
        });
        self.shot_cache.retain(|(file, _, _, _, _), _| {
            *file != canonical && *file != path && !removed_files.contains(file)
        });
    }

    fn invalidate_all(&mut self) {
        self.docs.clear();
        self.shot_cache.clear();
    }

    /// The hot document for `(path, viewport)`, rebuilt when the file's bytes changed.
    fn doc(&mut self, path: &Path, viewport: [u32; 2]) -> Result<&mut ArtboardDoc, ServerError> {
        let canonical = canonical_file(path)?;
        let html = read_html(&canonical)?;
        let revision = content_revision(&html);
        self.clock += 1;
        let now = self.clock;
        let key = (canonical.clone(), viewport);
        let fresh = self
            .docs
            .get(&key)
            .is_some_and(|cached| cached.doc.revision == revision);
        if !fresh {
            if let Some(cached) = self.docs.get_mut(&key) {
                cached.doc.reload_html(html)?;
                self.shot_cache
                    .retain(|(file, _, _, _, rev), _| *file != canonical || *rev == revision);
            } else {
                if self.docs.len() >= self.max_docs {
                    self.evict_oldest();
                }
                let started = Instant::now();
                let doc =
                    ArtboardDoc::from_file_with_html(&canonical, html, revision, viewport, 1.0)?;
                tracing::debug!(
                    path = %canonical.display(),
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    "loaded artboard"
                );
                self.docs.insert(
                    key.clone(),
                    CachedDoc {
                        doc,
                        last_used: now,
                    },
                );
            }
        }
        let cached = self.docs.get_mut(&key).expect("document cached above");
        cached.last_used = now;
        Ok(&mut cached.doc)
    }

    fn evict_oldest(&mut self) {
        if let Some(oldest) = self
            .docs
            .iter()
            .min_by_key(|(_, cached)| cached.last_used)
            .map(|(key, _)| key.clone())
        {
            self.docs.remove(&oldest);
        }
    }

    fn evict_oldest_shot(&mut self) {
        if let Some(oldest) = self
            .shot_cache
            .iter()
            .min_by_key(|(_, cached)| cached.last_used)
            .map(|(key, _)| key.clone())
        {
            self.shot_cache.remove(&oldest);
        }
    }

    fn inspect(
        &mut self,
        path: &Path,
        viewport: [u32; 2],
        selector: Option<&str>,
        point: Option<(f64, f64)>,
        limit: Option<usize>,
    ) -> Result<InspectOutput, ServerError> {
        let doc = self.doc(path, viewport)?;
        let selector = selector.map(str::trim).filter(|s| !s.is_empty());
        let (mut elements, hit) = match point {
            Some((x, y)) => {
                let mut stack = hit_test_stack(doc, x, y);
                if let Some(selector) = selector {
                    let wanted = matching_spans(doc, selector);
                    stack.retain(|el| wanted.contains(&span_key(el.byte_span)));
                }
                (stack, hit_test(doc, x, y))
            }
            None => match selector {
                Some(selector) => (select(doc, selector), None),
                None => (inspect_elements(doc), None),
            },
        };
        let total = elements.len();
        let whole_artboard = point.is_none() && selector.is_none();
        let limit = limit
            .unwrap_or(if whole_artboard {
                DEFAULT_INSPECT_ALL_LIMIT
            } else {
                DEFAULT_INSPECT_LIMIT
            })
            .clamp(1, MAX_INSPECT_LIMIT);
        elements.truncate(limit);
        let hint = (total > elements.len()).then(|| {
            format!(
                "Showing the first {} of {total} elements. Pass selector to narrow it, limit \
                 (up to {MAX_INSPECT_LIMIT}) for more, or use artboard.tree for the outline.",
                elements.len()
            )
        });
        let overflows = diagnose_overflows(doc);
        let net_failures = doc.net_failures();
        Ok(InspectOutput {
            file: display(doc.path.as_deref().unwrap_or(path)),
            revision: doc.revision.clone(),
            viewport: doc.viewport,
            title: doc.title(),
            hit,
            truncated: total > elements.len(),
            hint,
            total,
            elements,
            overflows,
            net_failures,
        })
    }

    fn tree(
        &mut self,
        path: &Path,
        viewport: [u32; 2],
        max_depth: Option<usize>,
    ) -> Result<TreeOutput, ServerError> {
        let doc = self.doc(path, viewport)?;
        let tree = artboard_tree(doc, max_depth);
        let overflows = diagnose_overflows(doc).len();
        let net_failures = doc.net_failures().len();
        Ok(TreeOutput {
            file: display(doc.path.as_deref().unwrap_or(path)),
            revision: doc.revision.clone(),
            viewport: doc.viewport,
            tree,
            overflows,
            net_failures,
        })
    }

    fn patch(
        &mut self,
        path: &Path,
        viewport: [u32; 2],
        patch: &StylePatch,
        expected_revision: Option<&str>,
        guard: Option<&SelfWriteGuard>,
    ) -> Result<PatchOutput, ServerError> {
        let canonical = canonical_file(path)?;
        let html = read_html(&canonical)?;
        let current = content_revision(&html);
        if let Some(expected) = expected_revision.map(str::trim).filter(|r| !r.is_empty())
            && !expected.eq_ignore_ascii_case(&current)
        {
            return Err(ServerError::conflict(
                format!(
                    "{} changed since revision {}: it is now at {}. Inspect it again and retry.",
                    file_name(&canonical),
                    short(expected),
                    short(&current)
                ),
                json!({ "revision": current, "expected": expected }),
            ));
        }
        let result = apply_patch(&html, patch)?;
        let deleted = patch.delete == Some(true);
        let revision = if result.changed {
            if let Some(guard) = guard {
                guard.mark_self_write(&canonical, result.html.as_bytes());
            }
            let new_revision = write_atomic(&canonical, &result.html)?;
            self.shot_cache
                .retain(|(file, _, _, _, _), _| *file != canonical);
            // Fast path: for plain-text-only patches on a cached doc at the matching revision,
            // mutate the DOM text node in place instead of re-parsing HTML/CSS on the next read.
            let text_only = patch.text.is_some()
                && patch.styles.is_none()
                && patch.nudge.is_none()
                && patch.resize.is_none()
                && patch.visible.is_none()
                && !deleted;
            if text_only
                && let Some(new_text) = patch.text.as_deref()
                && let Some(cached) = self.docs.get_mut(&(canonical.clone(), viewport))
                && cached.doc.revision == current
            {
                let selector = patch.selector.as_deref().map(str::to_owned).or_else(|| {
                    patch
                        .byte_span
                        .and_then(|span| cached.doc.source_map.find_by_byte_span(span))
                        .map(|el| el.selector.clone())
                });
                if let Some(selector) = selector {
                    let _ = cached.doc.update_text_in_place(
                        &selector,
                        new_text,
                        result.html.clone(),
                        Some(new_revision.clone()),
                        true,
                    );
                }
            }
            new_revision
        } else {
            current.clone()
        };
        let line = SourceMap::line_of_offset(&result.html, result.new_span.start);
        let element = if deleted {
            None
        } else {
            let doc = self.doc(&canonical, viewport)?;
            patch
                .selector
                .as_deref()
                .and_then(|selector| find_element_by_selector(doc, selector))
                .or_else(|| {
                    let source = doc.source_map.find_by_byte_span(result.new_span)?;
                    find_element_by_selector(doc, &source.selector.clone())
                })
        };
        Ok(PatchOutput {
            file: display(&canonical),
            changed: result.changed,
            revision,
            previous_revision: current,
            old_span: result.old_span,
            new_span: result.new_span,
            line,
            deleted: deleted && result.changed,
            element,
        })
    }

    fn shot(
        &mut self,
        path: &Path,
        viewport: [u32; 2],
        selector: Option<&str>,
        scale: f32,
    ) -> Result<ShotOutput, ServerError> {
        if !scale.is_finite() || !(MIN_SHOT_SCALE..=MAX_SHOT_SCALE).contains(&scale) {
            return Err(ServerError::bad_request(format!(
                "scale must be between {MIN_SHOT_SCALE} and {MAX_SHOT_SCALE}"
            )));
        }
        let selector = selector.map(str::trim).filter(|s| !s.is_empty());
        let (canonical, revision, doc_viewport, crop) = {
            let doc = self.doc(path, viewport)?;
            let crop = match selector {
                Some(selector) => {
                    let element = find_element_by_selector(doc, selector).ok_or_else(|| {
                        ServerError::not_found(format!(
                            "No element matches `{selector}` in {}",
                            file_name(path)
                        ))
                    })?;
                    Some(crop_rect(element.rect, doc.viewport).ok_or_else(|| {
                        ServerError::bad_request(format!(
                            "`{selector}` has no visible box inside the {}x{} viewport",
                            doc.viewport[0], doc.viewport[1]
                        ))
                    })?)
                }
                None => None,
            };
            let canonical = doc.path.clone().unwrap_or_else(|| {
                std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
            });
            (canonical, doc.revision.clone(), doc.viewport, crop)
        };
        let shot_key: ShotKey = (
            canonical.clone(),
            doc_viewport,
            scale.to_bits(),
            crop.map(rect_bits),
            revision.clone(),
        );
        let started = Instant::now();
        if let Some(cached) = self.shot_cache.get_mut(&shot_key) {
            self.clock += 1;
            cached.last_used = self.clock;
            let render_ms = started.elapsed().as_secs_f64() * 1000.0;
            return Ok(ShotOutput {
                png_base64: cached.png_base64.clone(),
                width: cached.width,
                height: cached.height,
                revision,
                scale,
                viewport: doc_viewport,
                crop,
                selector: selector.map(str::to_string),
                render_ms,
                overflows: cached.overflows.clone(),
                net_failures: cached.net_failures.clone(),
                cached: true,
            });
        }
        let doc_key = (canonical, doc_viewport);
        let doc = &mut self
            .docs
            .get_mut(&doc_key)
            .expect("document cached above")
            .doc;
        let shot = render_artboard_png(doc, scale, crop).map_err(|error| {
            ServerError::internal(format!("Rendering {} failed: {error}", file_name(path)))
        })?;
        let overflows = diagnose_overflows(doc);
        let net_failures = doc.net_failures();
        let png_base64 = BASE64_STANDARD.encode(&shot.png);
        let render_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.clock += 1;
        let now = self.clock;
        if self.shot_cache.len() >= MAX_CACHED_SHOTS {
            self.evict_oldest_shot();
        }
        self.shot_cache.insert(
            shot_key,
            CachedShot {
                png_base64: png_base64.clone(),
                width: shot.width,
                height: shot.height,
                overflows: overflows.clone(),
                net_failures: net_failures.clone(),
                last_used: now,
            },
        );
        Ok(ShotOutput {
            png_base64,
            width: shot.width,
            height: shot.height,
            revision,
            scale,
            viewport: doc_viewport,
            crop,
            selector: selector.map(str::to_string),
            render_ms,
            overflows,
            net_failures,
            cached: false,
        })
    }

    fn export_pdf(
        &mut self,
        items: &[(PathBuf, [u32; 2])],
        out_path: &Path,
        compression: PdfCompression,
    ) -> Result<PdfOutput, ServerError> {
        if items.is_empty() {
            return Err(ServerError::bad_request("There are no artboards to export"));
        }
        // Take each document out of the cache (refreshed first) so all of them can be borrowed
        // mutably at once; a repeated page gets its own fresh copy. Cached ones go back after.
        let mut taken: Vec<(DocKey, ArtboardDoc, bool)> = Vec::with_capacity(items.len());
        let mut seen: HashSet<DocKey> = HashSet::new();
        for (path, viewport) in items {
            self.doc(path, *viewport)?;
            let key = (canonical_file(path)?, *viewport);
            if seen.insert(key.clone())
                && let Some(cached) = self.docs.remove(&key)
            {
                taken.push((key, cached.doc, true));
            } else {
                let doc = ArtboardDoc::from_file(&key.0, *viewport, 1.0)?;
                taken.push((key, doc, false));
            }
        }
        let started = Instant::now();
        let result = {
            let mut docs: Vec<&mut ArtboardDoc> = taken.iter_mut().map(|(_, doc, _)| doc).collect();
            export_deck_pdf_with(&mut docs, out_path, compression)
        };
        let render_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.clock += 1;
        for (key, doc, cached) in taken {
            if cached {
                self.docs.insert(
                    key,
                    CachedDoc {
                        doc,
                        last_used: self.clock,
                    },
                );
            }
        }
        let pages = result.map_err(|error| {
            ServerError::internal(format!("Exporting {} failed: {error}", out_path.display()))
        })?;
        let bytes = std::fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
        Ok(PdfOutput {
            path: display(out_path),
            pages,
            bytes,
            compression: compression.as_str().to_owned(),
            render_ms,
        })
    }
}

fn canonical_file(path: &Path) -> Result<PathBuf, ServerError> {
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ServerError::not_found(format!("No artboard file at {}", path.display()))
        } else {
            ServerError::internal(format!("Cannot open {}: {error}", path.display()))
        }
    })?;
    if !canonical.is_file() {
        return Err(ServerError::bad_request(format!(
            "{} is not a file",
            path.display()
        )));
    }
    Ok(canonical)
}

fn read_html(path: &Path) -> Result<String, ServerError> {
    let bytes = std::fs::read(path).map_err(|source| {
        ServerError::from(HtmlError::Io {
            path: path.to_path_buf(),
            source,
        })
    })?;
    String::from_utf8(bytes).map_err(|_| HtmlError::NotUtf8(path.to_path_buf()).into())
}

fn span_key(span: ByteSpan) -> (usize, usize) {
    (span.start, span.end)
}

fn matching_spans(doc: &ArtboardDoc, selector: &str) -> HashSet<(usize, usize)> {
    let mut spans: HashSet<(usize, usize)> = doc
        .source_map
        .select_all(selector)
        .iter()
        .map(|el| span_key(el.byte_span))
        .collect();
    if spans.is_empty()
        && let Some(found) = find_element_by_selector(doc, selector)
    {
        spans.insert(span_key(found.byte_span));
    }
    spans
}

/// Every laid-out element matching `selector`, in document order.
fn select(doc: &ArtboardDoc, selector: &str) -> Vec<ElementHit> {
    let wanted = matching_spans(doc, selector);
    if wanted.is_empty() {
        return Vec::new();
    }
    let found: Vec<ElementHit> = inspect_elements(doc)
        .into_iter()
        .filter(|el| wanted.contains(&span_key(el.byte_span)))
        .collect();
    if found.is_empty() {
        find_element_by_selector(doc, selector)
            .into_iter()
            .collect()
    } else {
        found
    }
}

/// The element box clipped to the viewport and snapped out to whole CSS pixels.
fn crop_rect(rect: Rect, viewport: [u32; 2]) -> Option<Rect> {
    let (vw, vh) = (f64::from(viewport[0]), f64::from(viewport[1]));
    let x0 = rect.x.max(0.0).floor();
    let y0 = rect.y.max(0.0).floor();
    let x1 = rect.right().min(vw).ceil();
    let y1 = rect.bottom().min(vh).ceil();
    (x1 > x0 && y1 > y0 && rect.x.is_finite() && rect.y.is_finite())
        .then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn rect_bits(rect: Rect) -> [u64; 4] {
    [
        rect.x.to_bits(),
        rect.y.to_bits(),
        rect.w.to_bits(),
        rect.h.to_bits(),
    ]
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn short(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_rect_clips_and_snaps() {
        let crop = crop_rect(Rect::new(-10.5, 20.2, 100.0, 2000.0), [1920, 1080]).unwrap();
        assert_eq!(crop, Rect::new(0.0, 20.0, 90.0, 1060.0));
        assert!(crop_rect(Rect::new(2000.0, 0.0, 10.0, 10.0), [1920, 1080]).is_none());
        assert!(crop_rect(Rect::new(10.0, 10.0, 0.0, 10.0), [1920, 1080]).is_none());
    }

    #[test]
    fn short_revision() {
        assert_eq!(short("0123456789abcdef"), "0123456789ab");
        assert_eq!(short("abc"), "abc");
    }
}
