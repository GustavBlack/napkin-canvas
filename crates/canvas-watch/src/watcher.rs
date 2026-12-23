//! Debounced workspace watcher with self-write suppression.
//!
//! A `notify` watcher forwards raw paths to a dedicated worker thread, which waits for a
//! [`DEBOUNCE_WINDOW`] of quiet (atomic renames and save bursts collapse into one batch), then
//! re-reads the affected files and diffs them against the last known content hashes. Only real
//! content changes become [`WatchEvent`]s, so duplicate OS notifications, metadata touches and
//! the canvas's own writes (see [`SelfWriteGuard`]) never echo back to subscribers.
//!
//! Notifications are not the only way in. The OS may drop them (FSEvents does under load), so
//! while it is quiet the worker also looks over the workspace every [`SWEEP_INTERVAL`] for
//! files whose size or modification time is not what it last read, and handles them as if they
//! had been reported. A file an agent has just saved therefore always reaches the board.
//!
//! The worker is a plain thread, so [`WorkspaceWatcher::start`] works with or without a Tokio
//! runtime; events fan out over a `tokio::sync::broadcast` channel.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::broadcast;

use crate::WatchError;
use crate::discover::{
    self, DiscoveredArtboard, absolute_normalized, analyze_artboard, collect_html_files,
    collect_html_files_under, is_artboard_path, is_css_path, is_in_ignored_dir, natural_path_cmp,
    normalize_path, sha256_hex,
};

/// Quiet period after the last filesystem notification before a batch is processed.
pub const DEBOUNCE_WINDOW: Duration = Duration::from_millis(35);

/// Upper bound on how long a continuous stream of notifications can postpone processing.
pub const MAX_BATCH_DELAY: Duration = Duration::from_millis(250);

/// How often the workspace is checked for changes no notification arrived for. A check lists
/// the artboards and stats them and the files they use; nothing is read unless it changed.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(2);

/// A check may take at most one part in this many of the time between checks, so a slow disk
/// or a very large workspace is looked over less often.
const SWEEP_DUTY: u32 = 50;

/// How long a [`SelfWriteGuard`] mark stays valid.
pub const SELF_WRITE_TTL: Duration = Duration::from_secs(3);

/// Capacity of the broadcast channel; slow subscribers past this see `RecvError::Lagged`.
const EVENT_CAPACITY: usize = 1024;

/// Pending self-write hashes remembered per path (rapid successive saves of one file).
const MAX_MARKS_PER_PATH: usize = 16;

/// A content-level change in the watched workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// An existing artboard's bytes changed; `revision` is the new SHA-256.
    ArtboardChanged { path: PathBuf, revision: String },
    /// A new artboard appeared (its `order` reflects the updated deck).
    ArtboardAdded { artboard: DiscoveredArtboard },
    /// An artboard was deleted or moved away.
    ArtboardRemoved { path: PathBuf },
    /// A file referenced by artboards (stylesheet, image, font, ...) changed, appeared or was
    /// deleted. `affected_artboards` is in deck order.
    AssetChanged {
        path: PathBuf,
        affected_artboards: Vec<PathBuf>,
    },
}

// ---------------------------------------------------------------------------------------------
// Self-write suppression.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Ttl(Duration);

impl Default for Ttl {
    fn default() -> Self {
        Self(SELF_WRITE_TTL)
    }
}

/// Remembers content the canvas itself just wrote so the resulting notification is dropped.
///
/// Matching is by exact SHA-256 within the TTL (3 s by default): if someone else writes
/// different bytes to the same file in that window, the change still goes through. Several
/// marks per path are kept, so back-to-back saves are all recognised. Clones share state.
#[derive(Debug, Clone, Default)]
pub struct SelfWriteGuard {
    marks: Arc<Mutex<HashMap<PathBuf, Vec<(String, Instant)>>>>,
    ttl: Ttl,
}

impl SelfWriteGuard {
    /// Guard with the default [`SELF_WRITE_TTL`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Guard with a custom TTL.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            marks: Arc::default(),
            ttl: Ttl(ttl),
        }
    }

    /// How long a mark stays valid.
    pub fn ttl(&self) -> Duration {
        self.ttl.0
    }

    /// Records that `content` is about to be (or was just) written to `path` by us.
    pub fn mark_self_write(&self, path: &Path, content: &[u8]) {
        self.mark_self_write_hash(path, &sha256_hex(content));
    }

    /// Like [`mark_self_write`](Self::mark_self_write) with a precomputed hex SHA-256.
    pub fn mark_self_write_hash(&self, path: &Path, sha256: &str) {
        let key = guard_key(path);
        let hash = sha256.to_ascii_lowercase();
        let now = Instant::now();
        let mut marks = lock(&self.marks);
        prune(&mut marks, now, self.ttl.0);
        let entries = marks.entry(key).or_default();
        entries.retain(|(existing, _)| *existing != hash);
        entries.push((hash, now));
        if entries.len() > MAX_MARKS_PER_PATH {
            entries.remove(0);
        }
    }

    /// Whether `path` currently holding content `current_sha256` is one of our own unexpired
    /// writes.
    pub fn is_self_write(&self, path: &Path, current_sha256: &str) -> bool {
        let key = guard_key(path);
        let now = Instant::now();
        let mut marks = lock(&self.marks);
        prune(&mut marks, now, self.ttl.0);
        marks.get(&key).is_some_and(|entries| {
            entries
                .iter()
                .any(|(hash, _)| hash.eq_ignore_ascii_case(current_sha256))
        })
    }

    /// Drops every mark for `path`.
    pub fn forget(&self, path: &Path) {
        lock(&self.marks).remove(&guard_key(path));
    }

    /// Drops all marks.
    pub fn clear(&self) {
        lock(&self.marks).clear();
    }
}

fn prune(marks: &mut HashMap<PathBuf, Vec<(String, Instant)>>, now: Instant, ttl: Duration) {
    marks.retain(|_, entries| {
        entries.retain(|(_, at)| now.duration_since(*at) < ttl);
        !entries.is_empty()
    });
}

/// Canonical key so `/var/...` vs `/private/var/...` or `./x` spellings of one file match, even
/// before the file exists or after it is gone.
fn guard_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    let absolute = absolute_normalized(path);
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => match fs::canonicalize(parent) {
            Ok(parent) => parent.join(name),
            Err(_) => absolute,
        },
        _ => absolute,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A worker over a folder with no OS watcher behind it: what is left when every notification
/// is lost.
#[cfg(test)]
pub(crate) struct Unwatched {
    worker: Worker,
    events: broadcast::Receiver<WatchEvent>,
}

#[cfg(test)]
impl Unwatched {
    pub(crate) fn scan(root: &Path) -> Self {
        let (tx, events) = broadcast::channel(EVENT_CAPACITY);
        let worker = Worker {
            state: Arc::new(Mutex::new(State::scan(root).expect("scan"))),
            guard: SelfWriteGuard::default(),
            events: tx,
        };
        Self { worker, events }
    }

    /// One look over the folder, and the events it led to.
    pub(crate) fn sweep(&mut self) -> Vec<WatchEvent> {
        self.worker.sweep();
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Workspace state.
// ---------------------------------------------------------------------------------------------

struct State {
    root: PathBuf,
    artboards: HashMap<PathBuf, DiscoveredArtboard>,
    /// Artboard -> every local file it depends on (transitively through stylesheets).
    deps: HashMap<PathBuf, Vec<PathBuf>>,
    /// Referenced asset -> last seen SHA-256 (`None` = known to be missing).
    assets: HashMap<PathBuf, Option<String>>,
    /// Artboard or asset -> what the file looked like just before it was last read.
    stamps: HashMap<PathBuf, Stamp>,
}

/// Size and modification time of a file; `None` when it is not there (or is not a file).
type Stamp = Option<(u64, std::time::SystemTime)>;

fn stamp_of(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    Some((meta.len(), meta.modified().ok()?))
}

enum FileRead {
    Present(Vec<u8>),
    Missing,
    Unreadable,
}

fn read_regular_file(path: &Path) -> FileRead {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => match fs::read(path) {
            Ok(bytes) => FileRead::Present(bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => FileRead::Missing,
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "cannot read file");
                FileRead::Unreadable
            }
        },
        Ok(_) => FileRead::Missing,
        Err(err) if err.kind() == io::ErrorKind::NotFound => FileRead::Missing,
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "cannot stat file");
            FileRead::Unreadable
        }
    }
}

impl State {
    fn scan(root: &Path) -> Result<Self, WatchError> {
        let mut state = Self {
            root: root.to_path_buf(),
            artboards: HashMap::new(),
            deps: HashMap::new(),
            assets: HashMap::new(),
            stamps: HashMap::new(),
        };
        for path in collect_html_files(root)? {
            state.stamps.insert(path.clone(), stamp_of(&path));
            if let FileRead::Present(bytes) = read_regular_file(&path) {
                let revision = sha256_hex(&bytes);
                state.insert(analyze_artboard(root, &path, &bytes, revision), 0);
            }
        }
        state.renumber();
        state.sync_assets();
        Ok(state)
    }

    fn insert(&mut self, analysis: discover::ArtboardAnalysis, order: u32) {
        let mut artboard = analysis.artboard;
        artboard.order = order;
        self.deps.insert(artboard.path.clone(), analysis.deps);
        self.artboards.insert(artboard.path.clone(), artboard);
    }

    fn renumber(&mut self) {
        let mut boards: Vec<&mut DiscoveredArtboard> = self.artboards.values_mut().collect();
        boards.sort_by(|a, b| natural_path_cmp(&a.rel_path, &b.rel_path));
        for (index, board) in boards.into_iter().enumerate() {
            board.order = u32::try_from(index + 1).unwrap_or(u32::MAX);
        }
    }

    fn sorted_artboards(&self) -> Vec<DiscoveredArtboard> {
        let mut boards: Vec<_> = self.artboards.values().cloned().collect();
        boards.sort_by_key(|board| board.order);
        boards
    }

    fn referenced_assets(&self) -> HashSet<PathBuf> {
        self.deps.values().flatten().cloned().collect()
    }

    /// Forgets assets nobody references any more and records a baseline hash for new ones.
    fn sync_assets(&mut self) {
        let referenced = self.referenced_assets();
        self.assets.retain(|path, _| referenced.contains(path));
        let root = &self.root;
        self.stamps
            .retain(|path, _| referenced.contains(path) || is_artboard_path(root, path));
        for path in referenced {
            if !self.assets.contains_key(&path) {
                self.stamps.insert(path.clone(), stamp_of(&path));
                let hash = match read_regular_file(&path) {
                    FileRead::Present(bytes) => Some(sha256_hex(&bytes)),
                    FileRead::Missing | FileRead::Unreadable => None,
                };
                self.assets.insert(path, hash);
            }
        }
    }

    /// Artboards that depend on `asset`, in deck order.
    fn dependents(&self, asset: &Path) -> Vec<PathBuf> {
        let mut boards: Vec<&DiscoveredArtboard> = self
            .deps
            .iter()
            .filter(|(_, deps)| deps.iter().any(|dep| dep == asset))
            .filter_map(|(board, _)| self.artboards.get(board))
            .collect();
        boards.sort_by_key(|board| board.order);
        boards.into_iter().map(|board| board.path.clone()).collect()
    }

    /// Artboard paths worth re-checking for a batch of raw notification paths.
    fn artboard_candidates(&self, paths: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        let mut candidates = BTreeSet::new();
        for path in paths {
            if is_artboard_path(&self.root, path) {
                candidates.insert(path.clone());
            }
            let is_subdir = path.starts_with(&self.root) && *path != self.root;
            if !is_subdir || is_in_ignored_dir(&self.root, path) {
                continue;
            }
            // Directory-level events: a folder moved in brings unseen artboards, a folder
            // removed or moved away takes known ones with it.
            match fs::metadata(path) {
                Ok(meta) if meta.is_dir() => {
                    for file in collect_html_files_under(&self.root, path) {
                        if !self.artboards.contains_key(&file) {
                            candidates.insert(file);
                        }
                    }
                    for known in self.artboards.keys() {
                        if known.starts_with(path) && !known.exists() {
                            candidates.insert(known.clone());
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    for known in self.artboards.keys() {
                        if known.starts_with(path) && known != path {
                            candidates.insert(known.clone());
                        }
                    }
                }
            }
        }
        candidates
    }

    /// Referenced assets touched by a batch (the path itself or a directory containing it).
    /// Artboards and assets that are not as they were when last read: new, gone, or with
    /// another size or modification time. Costs one directory listing and one `stat` per file.
    fn unnoticed(&self) -> BTreeSet<PathBuf> {
        let on_disk: HashSet<PathBuf> = match collect_html_files(&self.root) {
            Ok(found) => found.into_iter().collect(),
            Err(err) => {
                tracing::debug!(%err, "cannot list the workspace");
                return BTreeSet::new();
            }
        };
        let gone = self
            .artboards
            .keys()
            .filter(|known| !on_disk.contains(*known));
        on_disk
            .iter()
            .chain(self.assets.keys())
            .filter(|path| self.stamps.get(*path) != Some(&stamp_of(path)))
            .chain(gone)
            .cloned()
            .collect()
    }

    fn asset_candidates(&self, paths: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        let referenced = self.referenced_assets();
        let mut candidates = BTreeSet::new();
        for path in paths {
            if referenced.contains(path) {
                candidates.insert(path.clone());
            } else if !is_artboard_path(&self.root, path) {
                candidates.extend(
                    referenced
                        .iter()
                        .filter(|asset| asset.starts_with(path))
                        .cloned(),
                );
            }
        }
        candidates
    }
}

// ---------------------------------------------------------------------------------------------
// Worker.
// ---------------------------------------------------------------------------------------------

enum Msg {
    Paths(Vec<PathBuf>),
    Rescan,
    Shutdown,
}

#[derive(Default)]
struct Batch {
    paths: BTreeSet<PathBuf>,
    rescan: bool,
}

impl Batch {
    /// Adds a message; returns `false` on shutdown.
    fn absorb(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Paths(paths) => {
                self.paths
                    .extend(paths.iter().map(|path| normalize_path(path)));
                true
            }
            Msg::Rescan => {
                self.rescan = true;
                true
            }
            Msg::Shutdown => false,
        }
    }
}

struct Worker {
    state: Arc<Mutex<State>>,
    guard: SelfWriteGuard,
    events: broadcast::Sender<WatchEvent>,
}

impl Worker {
    fn run(self, rx: mpsc::Receiver<Msg>) {
        let mut sweep_every = SWEEP_INTERVAL;
        loop {
            let first = match rx.recv_timeout(sweep_every) {
                Ok(first) => first,
                Err(RecvTimeoutError::Timeout) => {
                    sweep_every = SWEEP_INTERVAL.max(self.sweep() * SWEEP_DUTY);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let mut batch = Batch::default();
            if !batch.absorb(first) {
                return;
            }
            let started = Instant::now();
            loop {
                let Some(remaining) = MAX_BATCH_DELAY.checked_sub(started.elapsed()) else {
                    break;
                };
                match rx.recv_timeout(DEBOUNCE_WINDOW.min(remaining)) {
                    Ok(msg) => {
                        if !batch.absorb(msg) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        self.process(batch);
                        return;
                    }
                }
            }
            self.process(batch);
        }
    }

    /// Handles whatever changed without a notification, and returns how long looking took.
    fn sweep(&self) -> Duration {
        let started = Instant::now();
        let paths = lock(&self.state).unnoticed();
        let took = started.elapsed();
        if !paths.is_empty() {
            tracing::debug!(
                count = paths.len(),
                "workspace changes the OS did not report"
            );
            self.process(Batch {
                paths,
                rescan: false,
            });
        }
        took
    }

    fn process(&self, batch: Batch) {
        let mut out = Vec::new();
        {
            let mut state = lock(&self.state);
            let rescan = batch.rescan || batch.paths.contains(&state.root);

            let artboards = if rescan {
                let mut all: BTreeSet<PathBuf> = state.artboards.keys().cloned().collect();
                match collect_html_files(&state.root) {
                    Ok(found) => all.extend(found),
                    Err(err) => tracing::warn!(%err, "workspace rescan failed"),
                }
                all
            } else {
                state.artboard_candidates(&batch.paths)
            };
            for path in &artboards {
                self.reconcile_artboard(&mut state, path, &mut out);
            }
            state.renumber();

            let assets = if rescan {
                state.referenced_assets().into_iter().collect()
            } else {
                state.asset_candidates(&batch.paths)
            };
            for path in &assets {
                self.reconcile_asset(&mut state, path, &mut out);
            }
            state.sync_assets();

            for event in &mut out {
                if let WatchEvent::ArtboardAdded { artboard } = event {
                    if let Some(current) = state.artboards.get(&artboard.path) {
                        *artboard = current.clone();
                    }
                }
            }
        }
        for event in out {
            tracing::debug!(?event, "workspace change");
            // An error only means nobody is subscribed right now.
            let _ = self.events.send(event);
        }
    }

    fn reconcile_artboard(&self, state: &mut State, path: &Path, out: &mut Vec<WatchEvent>) {
        // Stamped before reading: a write that lands in between is seen by the next sweep.
        let stamp = stamp_of(path);
        let read = if is_artboard_path(&state.root, path) {
            read_regular_file(path)
        } else {
            FileRead::Missing
        };
        if matches!(read, FileRead::Missing) {
            state.stamps.remove(path);
        } else {
            state.stamps.insert(path.to_path_buf(), stamp);
        }
        let known = state.artboards.get(path).map(|board| board.order);
        match read {
            FileRead::Unreadable => {}
            FileRead::Missing => {
                if known.is_some() {
                    state.artboards.remove(path);
                    state.deps.remove(path);
                    out.push(WatchEvent::ArtboardRemoved {
                        path: path.to_path_buf(),
                    });
                }
            }
            FileRead::Present(bytes) => {
                let revision = sha256_hex(&bytes);
                if state
                    .artboards
                    .get(path)
                    .is_some_and(|board| board.revision == revision)
                {
                    return;
                }
                let analysis = analyze_artboard(&state.root, path, &bytes, revision.clone());
                let added = analysis.artboard.clone();
                state.insert(analysis, known.unwrap_or(0));
                if self.guard.is_self_write(path, &revision) {
                    tracing::trace!(path = %path.display(), "suppressed self-write");
                    return;
                }
                // Someone else's content superseded ours: stale marks must not hide a later
                // revert to the same bytes.
                self.guard.forget(path);
                out.push(match known {
                    Some(_) => WatchEvent::ArtboardChanged {
                        path: path.to_path_buf(),
                        revision,
                    },
                    None => WatchEvent::ArtboardAdded { artboard: added },
                });
            }
        }
    }

    fn reconcile_asset(&self, state: &mut State, path: &Path, out: &mut Vec<WatchEvent>) {
        state.stamps.insert(path.to_path_buf(), stamp_of(path));
        let current = match read_regular_file(path) {
            FileRead::Present(bytes) => Some(sha256_hex(&bytes)),
            FileRead::Missing => None,
            FileRead::Unreadable => return,
        };
        match state.assets.insert(path.to_path_buf(), current.clone()) {
            // First sighting (newly referenced): this is the baseline, not a change.
            None => return,
            Some(previous) if previous == current => return,
            Some(_) => {}
        }

        let affected = state.dependents(path);
        if is_css_path(path) {
            // `@import`s and `html, body { width/height }` may have changed with it. Keep each
            // artboard's revision: its own notification will report its own edits.
            for board in &affected {
                if let FileRead::Present(bytes) = read_regular_file(board) {
                    let (deps, viewport) = discover::reanalyze_dependencies(board, &bytes);
                    state.deps.insert(board.clone(), deps);
                    if let Some(entry) = state.artboards.get_mut(board) {
                        entry.viewport = viewport;
                    }
                }
            }
        }

        if current
            .as_deref()
            .is_some_and(|hash| self.guard.is_self_write(path, hash))
        {
            tracing::trace!(path = %path.display(), "suppressed self-write");
            return;
        }
        self.guard.forget(path);
        out.push(WatchEvent::AssetChanged {
            path: path.to_path_buf(),
            affected_artboards: affected,
        });
    }
}

fn is_relevant(kind: &EventKind) -> bool {
    match kind {
        // Opens and reads (including our own) must not loop back into the worker; a write
        // handle closing is the one access event that signals new content.
        EventKind::Access(access) => matches!(access, AccessKind::Close(AccessMode::Write)),
        _ => true,
    }
}

fn forward(tx: &mpsc::Sender<Msg>, result: notify::Result<notify::Event>) {
    match result {
        Ok(event) => {
            if event.need_rescan() {
                let _ = tx.send(Msg::Rescan);
            }
            if is_relevant(&event.kind) && !event.paths.is_empty() {
                let _ = tx.send(Msg::Paths(event.paths));
            }
        }
        Err(err) => {
            tracing::warn!(%err, "filesystem watcher error; scheduling a full rescan");
            let _ = tx.send(Msg::Rescan);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Public watcher handle.
// ---------------------------------------------------------------------------------------------

/// Live, debounced view of the artboards and assets under a workspace root.
///
/// Dropping it stops the OS watcher and joins the worker thread.
pub struct WorkspaceWatcher {
    root: PathBuf,
    state: Arc<Mutex<State>>,
    guard: SelfWriteGuard,
    events: broadcast::Sender<WatchEvent>,
    control: mpsc::Sender<Msg>,
    watcher: Option<RecommendedWatcher>,
    worker: Option<thread::JoinHandle<()>>,
}

impl WorkspaceWatcher {
    /// Scans `root` and starts watching it recursively. `root` is canonicalized, so every path
    /// in events and [`artboards`](Self::artboards) is canonical.
    pub fn start(root: PathBuf) -> Result<Self, WatchError> {
        let root =
            fs::canonicalize(&root).map_err(|source| WatchError::Io { path: root, source })?;
        if !root.is_dir() {
            return Err(WatchError::NotADirectory(root));
        }

        // Watch before the initial scan so nothing written during the scan is missed; the
        // buffered notifications are diffed against the scan result and dropped if stale.
        let (control, rx) = mpsc::channel();
        let notify_tx = control.clone();
        let mut watcher = notify::recommended_watcher(move |result| forward(&notify_tx, result))?;
        watcher.watch(&root, RecursiveMode::Recursive)?;

        let state = Arc::new(Mutex::new(State::scan(&root)?));
        let guard = SelfWriteGuard::default();
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let worker = Worker {
            state: Arc::clone(&state),
            guard: guard.clone(),
            events: events.clone(),
        };
        let worker = thread::Builder::new()
            .name("canvas-watch".into())
            .spawn(move || worker.run(rx))
            .map_err(WatchError::Thread)?;

        tracing::debug!(root = %root.display(), "workspace watcher started");
        Ok(Self {
            root,
            state,
            guard,
            events,
            control,
            watcher: Some(watcher),
            worker: Some(worker),
        })
    }

    /// New receiver for subsequent [`WatchEvent`]s.
    pub fn subscribe(&self) -> broadcast::Receiver<WatchEvent> {
        self.events.subscribe()
    }

    /// Shared handle to the guard consulted before emitting events.
    pub fn self_write_guard(&self) -> SelfWriteGuard {
        self.guard.clone()
    }

    /// Marks `content` as our own write to `path` (relative paths resolve against the root).
    /// Call it before writing so the notification is recognised however fast it arrives.
    pub fn mark_self_write(&self, path: &Path, content: &[u8]) {
        self.guard.mark_self_write(&self.resolve(path), content);
    }

    /// Current artboards in deck order.
    pub fn artboards(&self) -> Vec<DiscoveredArtboard> {
        lock(&self.state).sorted_artboards()
    }

    /// Artboards (in deck order) that depend on `asset` (relative paths resolve against the
    /// root).
    pub fn dependents_of(&self, asset: &Path) -> Vec<PathBuf> {
        lock(&self.state).dependents(&self.resolve(asset))
    }

    /// Asks the worker to re-scan the whole workspace and emit whatever changed.
    pub fn rescan(&self) {
        let _ = self.control.send(Msg::Rescan);
    }

    /// Canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_relative() {
            normalize_path(&self.root.join(path))
        } else {
            path.to_path_buf()
        }
    }
}

impl fmt::Debug for WorkspaceWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceWatcher")
            .field("root", &self.root)
            .field("artboards", &lock(&self.state).artboards.len())
            .finish_non_exhaustive()
    }
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        // Stop OS notifications first, then let the worker drain and exit.
        drop(self.watcher.take());
        let _ = self.control.send(Msg::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
