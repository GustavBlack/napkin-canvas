//! Local Axum HTTP + SSE server for `napkin-canvas`: real-time multi-agent collaboration (presence,
//! claims, mentions, long-poll waits), board operations, artboard inspection and surgical
//! patching, native Skia PNG screenshots and vector-text PDF export.
//!
//! - [`worker`]: one dedicated thread owns every Blitz [`canvas_html::ArtboardDoc`] (they are
//!   `!Send`), keeps them hot and serves inspect / patch / shot / PDF requests over a channel.
//! - [`collab`]: per-project presence hub, sequenced event ring, broadcast + `Notify` fan-out
//!   behind SSE, `events.wait` and `mention.wait`.
//! - [`routes`]: the Axum router (`POST /api/{op}`, `GET /api/events`, `GET /media/...`).
//! - [`server`]: configuration, workspace watcher bridge and lifecycle ([`bind_server`]).

pub mod auth;
pub mod collab;
pub mod fonts;
pub mod routes;
pub mod server;
pub mod web;
pub mod worker;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use canvas_html::{HtmlError, PatchError};
use canvas_model::ModelError;
use serde_json::{Map, Value, json};

pub use collab::{
    CollabState, EVENT_RING_CAPACITY, EventWaitOutput, ProjectHub, SequencedEvent, event_type,
};
pub use fonts::InstalledFont;
pub use routes::{AGENT_HEADER, OPERATIONS, router};
pub use server::{
    AppState, CanvasServer, CanvasServerHandle, DEFAULT_PORT, ServerConfig, bind_server,
    is_loopback_host, start_server,
};
pub use worker::{
    DocWorker, DocWorkerHandle, InspectOutput, PatchOutput, PdfOutput, ShotOutput, TreeOutput,
};

/// Every error an operation can return. The message is written for the agent or person who
/// asked and is sent verbatim as `{"error": "..."}` with the matching HTTP status.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ServerError {
    /// 400: the request is malformed or asks for something impossible.
    #[error("{0}")]
    BadRequest(String),
    /// 401: authentication is required or the supplied token/session is invalid.
    #[error("{0}")]
    Unauthorized(String),
    /// 403: the request came from a browser page that is not this machine's canvas.
    #[error("{0}")]
    Forbidden(String),
    /// 404: the card, element, file or operation does not exist.
    #[error("{0}")]
    NotFound(String),
    /// 409: a stale revision or a claim held by another agent. `details` is merged into the
    /// JSON error body (e.g. `{"holder": {...}}` or `{"revision": "..."}`).
    #[error("{message}")]
    Conflict { message: String, details: Value },
    /// 500: something broke on our side.
    #[error("{0}")]
    Internal(String),
    /// 500: a file or folder the server needs could not be read or written. The JSON error
    /// body names the `path` when it is known and, when the operating system refused access,
    /// carries `"code": "permission_denied"` and a `hint` on how to give it back.
    #[error("{message}")]
    Storage {
        message: String,
        path: Option<String>,
        permission_denied: bool,
    },
}

/// What to tell someone whose files the operating system will not let the server touch.
pub const PERMISSION_HINT: &str = "The operating system refused access to this file or folder. \
    On macOS, check System Settings > Privacy & Security > Files and Folders (or Full Disk \
    Access) for the app that started napkin, then retry. Nothing was lost: unsaved changes \
    stay in this window until they are saved.";

impl ServerError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::Unauthorized(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn conflict(message: impl Into<String>, details: Value) -> Self {
        Self::Conflict {
            message: message.into(),
            details,
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict { .. } => StatusCode::CONFLICT,
            Self::Internal(_) | Self::Storage { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// An I/O failure, naming the file or folder when it is known.
    pub fn storage(
        message: impl Into<String>,
        path: Option<&std::path::Path>,
        source: &std::io::Error,
    ) -> Self {
        Self::Storage {
            message: message.into(),
            path: path.map(|path| path.display().to_string()),
            permission_denied: source.kind() == std::io::ErrorKind::PermissionDenied,
        }
    }

    /// The JSON error body: `{"error": message, ...details}`.
    pub fn body(&self) -> Value {
        let mut body = Map::new();
        if let Self::Conflict {
            details: Value::Object(details),
            ..
        } = self
        {
            body.extend(details.clone());
        }
        if matches!(self, Self::Unauthorized(_)) {
            body.insert("authRequired".into(), Value::Bool(true));
        }
        if let Self::Storage {
            path,
            permission_denied,
            ..
        } = self
        {
            if let Some(path) = path {
                body.insert("path".into(), Value::String(path.clone()));
            }
            if *permission_denied {
                body.insert("code".into(), Value::String("permission_denied".into()));
                body.insert("hint".into(), Value::String(PERMISSION_HINT.into()));
            }
        }
        body.insert("error".into(), Value::String(self.to_string()));
        Value::Object(body)
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        if matches!(self, Self::Internal(_) | Self::Storage { .. }) {
            tracing::error!(error = %self, "request failed");
        }
        (self.status(), Json(self.body())).into_response()
    }
}

impl From<ModelError> for ServerError {
    fn from(error: ModelError) -> Self {
        match error {
            ModelError::CardNotFound { .. }
            | ModelError::AreaNotFound { .. }
            | ModelError::EdgeNotFound(_) => Self::NotFound(error.to_string()),
            ModelError::ClaimHeld {
                ref target_id,
                ref agent,
                expires_at_ms,
            } => Self::conflict(
                error.to_string(),
                json!({
                    "holder": {
                        "targetId": target_id,
                        "agent": agent,
                        "expiresAtMs": expires_at_ms,
                    }
                }),
            ),
            ModelError::InvalidName(_)
            | ModelError::SelfLoop
            | ModelError::InvalidEdge(_)
            | ModelError::InvalidInput(_)
            | ModelError::Mention(_)
            | ModelError::Json(_) => Self::BadRequest(error.to_string()),
            ModelError::Io(ref source) => Self::storage(error.to_string(), None, source),
            ModelError::IoAt {
                ref path,
                ref source,
            } => Self::storage(error.to_string(), Some(path), source),
        }
    }
}

impl From<HtmlError> for ServerError {
    fn from(error: HtmlError) -> Self {
        match &error {
            HtmlError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                Self::NotFound(error.to_string())
            }
            HtmlError::NotUtf8(_) | HtmlError::InvalidViewport { .. } | HtmlError::NoPath => {
                Self::BadRequest(error.to_string())
            }
            HtmlError::Io { path, source } => Self::storage(error.to_string(), Some(path), source),
            _ => Self::Internal(error.to_string()),
        }
    }
}

impl From<PatchError> for ServerError {
    fn from(error: PatchError) -> Self {
        match &error {
            PatchError::ElementNotFound(_) => Self::NotFound(error.to_string()),
            PatchError::StaleElement(_) => Self::conflict(error.to_string(), json!({})),
            PatchError::Io(source) => Self::storage(error.to_string(), None, source),
            _ => Self::BadRequest(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests;
