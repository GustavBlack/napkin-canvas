//! Server bootstrap and lifecycle: [`ServerConfig`], shared [`AppState`], the workspace
//! watcher bridge, and [`bind_server`] / [`start_server`].
//!
//! The native app embeds the server with [`bind_server`] on a background Tokio runtime and reads
//! events straight from [`AppState::subscribe`], with no HTTP round-trip.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use canvas_model::{ArtboardEntry, Board, BoardEvent, Card, CardKind, ModelError, Store, now_ms};
use canvas_watch::{DiscoveredArtboard, SelfWriteGuard, WatchEvent, WorkspaceWatcher};
use tokio::sync::{broadcast, oneshot, watch};
use tokio::task::JoinHandle;

use crate::ServerError;
use crate::collab::{CollabState, IDLE_AGENT_MS, ProjectHub, SequencedEvent};
use crate::worker::{DocWorker, DocWorkerHandle};

/// Port the canvas listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 4318;
/// How often expired claims and idle agents are swept.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(5);
/// How long a graceful shutdown waits for in-flight requests.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Returns `true` when `host` names a loopback address (`localhost`, `::1`, or `127.0.0.0/8`).
/// Wildcard bind addresses such as `0.0.0.0` and `::` are **not** loopback.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
        || host
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Where and how the server runs.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    /// `0` picks a free port (see [`CanvasServerHandle::addr`]).
    pub port: u16,
    /// Holds `projects/<project>/board.json`, media and exports.
    pub data_dir: PathBuf,
    /// Folder of `.html` artboards to watch and mirror onto `default_project`.
    pub workspace_dir: Option<PathBuf>,
    pub default_project: String,
    /// Optional bearer token protecting API, SSE, media, render and export routes.
    /// Never printed in `Debug` or logs.
    pub token: Option<String>,
    /// Explicit opt-in to bind a non-loopback host without `token` (e.g. behind an authenticating VPN).
    pub allow_insecure_no_auth: bool,
    /// Extra browser origins allowed to make cross-origin requests (and CORS preflights).
    pub allowed_origins: Vec<String>,
    /// External URL advertised to clients and trusted for reverse-proxy `Host`/`Origin` matching.
    pub public_url: Option<String>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("data_dir", &self.data_dir)
            .field("workspace_dir", &self.workspace_dir)
            .field("default_project", &self.default_project)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("allow_insecure_no_auth", &self.allow_insecure_no_auth)
            .field("allowed_origins", &self.allowed_origins)
            .field("public_url", &self.public_url)
            .finish()
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: DEFAULT_PORT,
            data_dir: PathBuf::from(".canvas-data"),
            workspace_dir: None,
            default_project: "default".to_string(),
            token: None,
            allow_insecure_no_auth: false,
            allowed_origins: Vec::new(),
            public_url: None,
        }
    }
}

impl ServerConfig {
    /// Serves `workspace` with its data in `<workspace>/.canvas-data` (which the watcher
    /// ignores).
    pub fn for_workspace(workspace: impl Into<PathBuf>) -> Self {
        let workspace = workspace.into();
        Self {
            data_dir: workspace.join(".canvas-data"),
            workspace_dir: Some(workspace),
            ..Self::default()
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.default_project = project.into();
        self
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }
}

/// Everything request handlers share.
pub struct AppState {
    pub config: ServerConfig,
    pub store: Arc<Store>,
    pub collab: Arc<CollabState>,
    pub worker: DocWorkerHandle,
    /// Marks the server's own file writes so the watcher does not echo them.
    pub guard: SelfWriteGuard,
    /// Canonical workspace folder, when one is watched.
    pub workspace: Option<PathBuf>,
    watcher: Mutex<Option<WorkspaceWatcher>>,
    shutdown: watch::Sender<bool>,
    pub started_at_ms: u64,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("config", &self.config)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Live events of `project` (board saves, presence, selection, reloads, broadcasts).
    pub fn subscribe(&self, project: &str) -> broadcast::Receiver<SequencedEvent> {
        self.collab.subscribe(project)
    }

    pub fn hub(&self, project: &str) -> Arc<ProjectHub> {
        self.collab.hub(project)
    }

    /// The folder relative paths of `project` resolve against: the workspace for the default
    /// project when one is watched, else `<data_dir>/projects/<project>` (created).
    pub fn project_root(&self, project: &str) -> Result<PathBuf, ServerError> {
        if project == self.config.default_project
            && let Some(workspace) = &self.workspace
        {
            return Ok(workspace.clone());
        }
        let dir = self.store.project_dir(project)?;
        std::fs::create_dir_all(&dir).map_err(ModelError::from)?;
        Ok(dir)
    }

    /// Whether `project` is the one mirroring the watched workspace.
    pub fn is_workspace_project(&self, project: &str) -> bool {
        self.workspace.is_some() && project == self.config.default_project
    }

    /// Artboards the workspace watcher currently knows, in deck order.
    pub fn discovered_artboards(&self) -> Vec<DiscoveredArtboard> {
        self.watcher
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(WorkspaceWatcher::artboards)
            .unwrap_or_default()
    }

    /// Runs a store operation on the blocking pool (board saves `fsync`).
    pub async fn run_store<T, E>(
        &self,
        work: impl FnOnce(&Store) -> Result<T, E> + Send + 'static,
    ) -> Result<T, ServerError>
    where
        T: Send + 'static,
        E: Into<ServerError> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || work(&store))
            .await
            .map_err(|error| ServerError::internal(format!("Board task failed: {error}")))?
            .map_err(Into::into)
    }

    /// The project's board.
    pub async fn board(&self, project: &str) -> Result<Board, ServerError> {
        let project = project.to_string();
        self.run_store(move |store| store.get(&project)).await
    }

    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown.borrow()
    }

    /// Resolves once the server starts shutting down.
    pub fn shutdown_signal(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let mut rx = self.shutdown.subscribe();
        async move {
            loop {
                if *rx.borrow_and_update() {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    /// Stops the watcher and the document worker.
    async fn finish(&self) {
        let watcher = self
            .watcher
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(watcher) = watcher {
            // Dropping joins the watcher thread.
            let _ = tokio::task::spawn_blocking(move || drop(watcher)).await;
        }
        self.worker.shutdown().await;
    }

    /// Projects that have a board on disk, plus every project with a live hub.
    pub fn known_projects(&self) -> Vec<String> {
        let mut projects: Vec<String> = std::fs::read_dir(self.store.root().join("projects"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().join("board.json").is_file())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| canvas_model::safe_name(name).is_ok())
            .collect();
        for hub in self.collab.hubs() {
            if !projects.iter().any(|p| p == hub.project()) {
                projects.push(hub.project().to_string());
            }
        }
        if !projects.contains(&self.config.default_project) {
            projects.push(self.config.default_project.clone());
        }
        projects
    }
}

/// A configured server, not yet listening.
pub struct CanvasServer {
    state: Arc<AppState>,
}

impl CanvasServer {
    /// Opens the store, starts the document worker and (with a workspace) the watcher, and
    /// mirrors the workspace's artboards onto the default project. Needs no Tokio runtime.
    pub fn new(mut config: ServerConfig) -> Result<Self, ServerError> {
        config.token = config
            .token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        config.public_url = config
            .public_url
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        if !is_loopback_host(&config.host)
            && config.token.is_none()
            && !config.allow_insecure_no_auth
        {
            return Err(ServerError::bad_request(format!(
                "Refusing to bind to non-loopback host `{}` without authentication. Set --token / NAPKIN_TOKEN (recommended), or pass --allow-insecure-no-auth if you are behind an authenticating tunnel or VPN.",
                config.host
            )));
        }
        canvas_model::safe_name(&config.default_project)?;
        std::fs::create_dir_all(&config.data_dir).map_err(|error| {
            ServerError::internal(format!(
                "Cannot create the data folder {}: {error}",
                config.data_dir.display()
            ))
        })?;
        let collab = Arc::new(CollabState::new());
        let listener = Arc::clone(&collab);
        let store = Arc::new(Store::new(config.data_dir.clone()).on_change(
            move |project, board| {
                listener.publish_board(project, board);
            },
        ));
        let worker = DocWorker::spawn().map_err(|error| {
            ServerError::internal(format!("Cannot start the document worker: {error}"))
        })?;

        let (watcher, workspace, guard) = match &config.workspace_dir {
            Some(dir) => {
                let watcher = WorkspaceWatcher::start(dir.clone()).map_err(|error| {
                    ServerError::bad_request(format!(
                        "Cannot watch the workspace {}: {error}",
                        dir.display()
                    ))
                })?;
                let workspace = watcher.root().to_path_buf();
                let guard = watcher.self_write_guard();
                (Some(watcher), Some(workspace), guard)
            }
            None => (None, None, SelfWriteGuard::new()),
        };
        let (shutdown, _) = watch::channel(false);
        let state = Arc::new(AppState {
            config,
            store,
            collab,
            worker,
            guard,
            workspace,
            watcher: Mutex::new(watcher),
            shutdown,
            started_at_ms: now_ms(),
        });
        if state.workspace.is_some() {
            let discovered = state.discovered_artboards();
            sync_workspace(&state.store, &state.config.default_project, &discovered)?;
            tracing::info!(
                artboards = discovered.len(),
                project = %state.config.default_project,
                "mirrored workspace artboards"
            );
        }
        Ok(Self { state })
    }

    pub fn state(&self) -> Arc<AppState> {
        Arc::clone(&self.state)
    }

    /// The HTTP router, for embedding in another server.
    pub fn router(&self) -> axum::Router {
        crate::routes::router(self.state())
    }

    /// Binds `host:port` and starts serving, plus the watcher bridge and the claim/idle sweeper.
    pub async fn bind(self) -> Result<CanvasServerHandle, ServerError> {
        let state = self.state;
        let config = &state.config;
        let listener = tokio::net::TcpListener::bind((config.host.as_str(), config.port))
            .await
            .map_err(|error| {
                ServerError::internal(format!(
                    "Cannot listen on {}:{}: {error}",
                    config.host, config.port
                ))
            })?;
        let addr = listener
            .local_addr()
            .map_err(|error| ServerError::internal(error.to_string()))?;
        let router = crate::routes::router(Arc::clone(&state));

        let mut background = Vec::new();
        let watch_events = state
            .watcher
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(WorkspaceWatcher::subscribe);
        if let Some(events) = watch_events {
            background.push(tokio::spawn(bridge(Arc::clone(&state), events)));
            let warm: Vec<(PathBuf, [u32; 2])> = state
                .discovered_artboards()
                .into_iter()
                .map(|a| (a.path, a.viewport))
                .collect();
            let worker = state.worker.clone();
            background.push(tokio::spawn(async move { worker.warm(warm).await }));
        }
        background.push(tokio::spawn(maintenance(Arc::clone(&state))));

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let serving = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let trigger = Arc::clone(&serving);
            let signal = async move {
                let _ = shutdown_rx.await;
                trigger.begin_shutdown();
            };
            if let Err(error) = axum::serve(listener, router)
                .with_graceful_shutdown(signal)
                .await
            {
                tracing::error!(%error, "canvas server stopped with an error");
            }
            serving.finish().await;
        });
        tracing::info!(%addr, "canvas server listening");
        Ok(CanvasServerHandle {
            addr,
            state,
            shutdown: Some(shutdown_tx),
            task: Some(task),
            background,
        })
    }
}

/// A running server. Dropping it shuts the server down.
pub struct CanvasServerHandle {
    pub addr: SocketAddr,
    pub state: Arc<AppState>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    background: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for CanvasServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasServerHandle")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl CanvasServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://host:port`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn state(&self) -> Arc<AppState> {
        Arc::clone(&self.state)
    }

    fn trigger(&mut self) {
        self.state.begin_shutdown();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }

    /// Ends SSE streams and long-polls, waits up to 5 s for in-flight requests, then stops the
    /// watcher and the document worker.
    pub async fn shutdown(mut self) {
        self.trigger();
        if let Some(task) = self.task.take()
            && tokio::time::timeout(SHUTDOWN_GRACE, task).await.is_err()
        {
            tracing::warn!("canvas server did not stop within the grace period");
            self.state.finish().await;
        }
        for task in self.background.drain(..) {
            task.abort();
        }
    }

    /// Waits until the server task ends (after a shutdown or an I/O error).
    pub async fn wait(&mut self) {
        if let Some(task) = self.task.as_mut() {
            let _ = task.await;
            self.task = None;
        }
    }
}

impl Drop for CanvasServerHandle {
    fn drop(&mut self) {
        self.trigger();
        for task in self.background.drain(..) {
            task.abort();
        }
    }
}

/// Binds and starts a server; see [`CanvasServer::new`] and [`CanvasServer::bind`].
pub async fn bind_server(config: ServerConfig) -> Result<CanvasServerHandle, ServerError> {
    CanvasServer::new(config)?.bind().await
}

/// Runs a server until Ctrl+C, then shuts it down gracefully (the `napkin serve` command).
pub async fn start_server(config: ServerConfig) -> Result<(), ServerError> {
    let handle = bind_server(config).await?;
    tracing::info!(url = %handle.url(), "canvas server ready (Ctrl+C to stop)");
    let signal = handle.state.shutdown_signal();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = signal => {}
    }
    handle.shutdown().await;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Workspace mirroring
// ---------------------------------------------------------------------------------------------

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Mirrors discovered artboards onto `project`. Cards already on the board keep their viewport
/// and relative deck order; newly added (non-excluded) files are inserted at their relative
/// natural-sort position and all artboard `order` values are densely assigned `1..=N` so
/// auto-discovery never creates duplicates or gaps (regardless of watcher batching or excluded
/// files remaining on disk). When no new artboards are added, existing `order` values are left
/// untouched.
pub(crate) fn sync_workspace(
    store: &Store,
    project: &str,
    discovered: &[DiscoveredArtboard],
) -> Result<Vec<Card>, ModelError> {
    if discovered.is_empty() {
        return Ok(Vec::new());
    }
    store.transact(project, |board| {
        let mut known_paths: HashSet<String> = HashSet::new();
        for card in &board.cards {
            if card.kind == CardKind::Artboard
                && let Some(path) = card.html_path.as_deref()
            {
                known_paths.insert(path.to_owned());
            }
        }
        let entries: Vec<ArtboardEntry> = discovered
            .iter()
            .map(|artboard| {
                let html_path = path_string(&artboard.path);
                let known = known_paths.contains(&html_path);
                ArtboardEntry {
                    title: Some(artboard.title.clone()),
                    viewport: (!known).then_some(artboard.viewport),
                    revision: Some(artboard.revision.clone()),
                    order: None,
                    html_path,
                }
            })
            .collect();
        let mut synced = board.sync_artboards(&entries);
        let fresh_paths: HashSet<&str> = entries
            .iter()
            .map(|entry| entry.html_path.as_str())
            .filter(|path| !known_paths.contains(*path) && !board.is_artboard_excluded(path))
            .collect();
        if !fresh_paths.is_empty() {
            assign_artboard_orders(board, &entries, &fresh_paths);
            for card in &mut synced {
                if let Some(updated) = board.card(&card.id) {
                    card.order = updated.order;
                }
            }
        }
        Ok(synced)
    })
}

/// Inserts newly discovered artboard cards (`fresh_paths`) into the board's existing deck
/// sequence using their relative order in `entries` (already sorted by `natural_path_cmp`),
/// then writes dense `1..=N` `order` values across every artboard card on `board` (including
/// off-workspace cards). Excluded files never participate. Processing fresh paths in `entries`
/// order and anchoring each right after its nearest already-placed predecessor (or right before
/// its nearest already-placed successor when none precedes it) preserves manual relative order
/// and is independent of how watcher batches split arrivals.
fn assign_artboard_orders(
    board: &mut Board,
    entries: &[ArtboardEntry],
    fresh_paths: &HashSet<&str>,
) {
    let mut seen = HashSet::new();
    let ordered_paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry.html_path.as_str())
        .filter(|path| seen.insert(*path))
        .collect();

    let mut path_of_id: HashMap<String, Option<String>> = HashMap::new();
    let mut existing: Vec<(String, u32, f64, f64)> = Vec::new();
    let mut fresh_card_id: HashMap<String, String> = HashMap::new();
    let mut placed_paths: HashSet<String> = HashSet::new();

    for card in &board.cards {
        if card.kind != CardKind::Artboard {
            continue;
        }
        path_of_id.insert(card.id.clone(), card.html_path.clone());
        if let Some(path) = card.html_path.as_deref()
            && fresh_paths.contains(path)
            && !fresh_card_id.contains_key(path)
        {
            fresh_card_id.insert(path.to_owned(), card.id.clone());
        } else {
            if let Some(path) = card.html_path.as_deref() {
                placed_paths.insert(path.to_owned());
            }
            existing.push((
                card.id.clone(),
                card.order.unwrap_or(u32::MAX),
                card.y,
                card.x,
            ));
        }
    }

    existing.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.3.total_cmp(&b.3))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut sequence: Vec<String> = existing.into_iter().map(|(id, _, _, _)| id).collect();

    for (i, &path) in ordered_paths.iter().enumerate() {
        let Some(new_id) = fresh_card_id.remove(path) else {
            continue;
        };
        let insert_at = if let Some(&prev) = ordered_paths[..i]
            .iter()
            .rev()
            .find(|&&candidate| placed_paths.contains(candidate))
        {
            sequence
                .iter()
                .rposition(|id| path_of_id.get(id).and_then(Option::as_deref) == Some(prev))
                .map_or(sequence.len(), |pos| pos + 1)
        } else if let Some(&next) = ordered_paths[i + 1..]
            .iter()
            .find(|&&candidate| placed_paths.contains(candidate))
        {
            sequence
                .iter()
                .position(|id| path_of_id.get(id).and_then(Option::as_deref) == Some(next))
                .unwrap_or(0)
        } else {
            sequence.len()
        };
        sequence.insert(insert_at, new_id);
        placed_paths.insert(path.to_owned());
    }

    for (index, id) in sequence.iter().enumerate() {
        if let Some(card) = board.card_mut(id) {
            card.order = Some(u32::try_from(index + 1).unwrap_or(u32::MAX));
        }
    }
}

/// Sets the revision of every artboard card showing `path` in every project and returns
/// `(project, card)` for each such card.
async fn refresh_cards(
    state: &Arc<AppState>,
    path: &Path,
    revision: Option<String>,
) -> Vec<(String, Card)> {
    let html_path = path_string(path);
    let projects = state.known_projects();
    let result = state
        .run_store(move |store| -> Result<Vec<(String, Card)>, ModelError> {
            let mut out = Vec::new();
            for project in projects {
                let cards = store.transact(&project, |board| {
                    let mut hit = Vec::new();
                    for card in board.cards.iter_mut().filter(|card| {
                        card.kind == CardKind::Artboard
                            && card.html_path.as_deref() == Some(html_path.as_str())
                    }) {
                        if let Some(revision) = &revision {
                            card.revision = Some(revision.clone());
                        }
                        hit.push(card.clone());
                    }
                    Ok(hit)
                })?;
                out.extend(cards.into_iter().map(|card| (project.clone(), card)));
            }
            Ok(out)
        })
        .await;
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, path = %path.display(), "could not refresh artboard cards");
        Vec::new()
    })
}

/// Publishes `artboard_reloaded` for each `(project, card)`.
pub(crate) fn publish_reloads(state: &AppState, cards: &[(String, Card)]) {
    for (project, card) in cards {
        state.collab.publish(
            project,
            BoardEvent::ArtboardReloaded {
                project: project.clone(),
                card_id: card.id.clone(),
                html_path: card.html_path.clone().unwrap_or_default(),
                revision: card.revision.clone().unwrap_or_default(),
            },
        );
    }
}

/// Updates the revision of every card showing `path` and publishes `artboard_reloaded` for
/// each (used after the server's own patches, which the watcher deliberately ignores).
pub(crate) async fn artboard_written(state: &Arc<AppState>, path: &Path, revision: String) {
    let cards = refresh_cards(state, path, Some(revision)).await;
    publish_reloads(state, &cards);
}

async fn resync(state: &Arc<AppState>) {
    let discovered = state.discovered_artboards();
    let project = state.config.default_project.clone();
    if let Err(error) = state
        .run_store(move |store| sync_workspace(store, &project, &discovered))
        .await
    {
        tracing::warn!(%error, "workspace resync failed");
    }
}

async fn handle_watch_event(state: &Arc<AppState>, event: WatchEvent) {
    tracing::debug!(?event, "workspace change");
    match event {
        WatchEvent::ArtboardChanged { path, revision } => {
            state.worker.invalidate(path.clone()).await;
            let cards = refresh_cards(state, &path, Some(revision)).await;
            publish_reloads(state, &cards);
        }
        WatchEvent::ArtboardAdded { artboard } => {
            state.worker.invalidate(artboard.path.clone()).await;
            resync(state).await;
        }
        WatchEvent::ArtboardRemoved { path } => {
            // The card stays (the file may come back); its document goes.
            state.worker.invalidate(path).await;
        }
        WatchEvent::AssetChanged {
            path,
            affected_artboards,
        } => {
            state.worker.invalidate(path).await;
            for artboard in &affected_artboards {
                state.worker.invalidate(artboard.clone()).await;
            }
            for artboard in affected_artboards {
                let cards = refresh_cards(state, &artboard, None).await;
                publish_reloads(state, &cards);
            }
        }
    }
}

/// Feeds watcher events into the store, the document worker and the event stream.
async fn bridge(state: Arc<AppState>, mut events: broadcast::Receiver<WatchEvent>) {
    let stop = state.shutdown_signal();
    tokio::pin!(stop);
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            () = &mut stop => break,
        };
        match event {
            Ok(event) => handle_watch_event(&state, event).await,
            Err(broadcast::error::RecvError::Lagged(missed)) => {
                tracing::warn!(missed, "watcher events lagged; resyncing the workspace");
                state.worker.invalidate_all().await;
                resync(&state).await;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Sweeps expired claims and idle agents.
async fn maintenance(state: Arc<AppState>) {
    let stop = state.shutdown_signal();
    tokio::pin!(stop);
    let mut tick = tokio::time::interval(MAINTENANCE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => state.collab.maintain(IDLE_AGENT_MS),
            () = &mut stop => break,
        }
    }
}
