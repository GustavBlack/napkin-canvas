//! Opt-in local Unix-socket QA driver (`NAPKIN_QA_SOCK=/path/to.sock`).
//!
//! Inert unless `NAPKIN_QA_SOCK` is explicitly set in the environment. When enabled, a local
//! `0600` Unix domain socket accepts one JSON command per connection, forwards it to the main
//! AppKit thread through [`EventLoopProxy::wake_up`], and returns the state of the
//! screen in front (`"screen"` is `"board"` or `"home"`) after the Metal frame has been presented.

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use serde_json::Value;
use winit::event_loop::EventLoopProxy;

/// One command queued for the main thread, with a reply channel.
pub(crate) struct QaRequest {
    pub payload: Value,
    pub reply: Sender<Value>,
}

/// Owns the receiver end (main thread) and cleans up the socket file on drop.
pub(crate) struct QaDriver {
    rx: Receiver<QaRequest>,
    #[cfg(unix)]
    path: PathBuf,
}

impl QaDriver {
    /// Starts the local QA listener iff `NAPKIN_QA_SOCK` is set and non-empty.
    #[cfg(unix)]
    pub(crate) fn from_env(proxy: EventLoopProxy) -> Option<Self> {
        let raw = std::env::var_os("NAPKIN_QA_SOCK")?;
        if raw.is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "NAPKIN_QA_SOCK bind failed");
                return None;
            }
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let (tx, rx) = mpsc::channel::<QaRequest>();
        let spawn = std::thread::Builder::new()
            .name("canvas-qa-driver".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    let mut line = String::new();
                    let read = {
                        let mut reader = BufReader::new(&stream);
                        reader.read_line(&mut line)
                    };
                    if read.is_err() || line.trim().is_empty() {
                        continue;
                    }
                    let response = match serde_json::from_str::<Value>(&line) {
                        Ok(payload) => {
                            let (reply_tx, reply_rx) = mpsc::channel();
                            if tx.send(QaRequest { payload, reply: reply_tx }).is_err() {
                                break;
                            }
                            proxy.wake_up();
                            reply_rx.recv().unwrap_or_else(|_| {
                                serde_json::json!({ "ok": false, "error": "app closed" })
                            })
                        }
                        Err(error) => {
                            serde_json::json!({ "ok": false, "error": format!("bad json: {error}") })
                        }
                    };
                    let mut out = serde_json::to_string(&response).unwrap_or_else(|_| "{}".into());
                    out.push('\n');
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                }
            });
        if let Err(error) = spawn {
            tracing::warn!(%error, "cannot start canvas-qa-driver thread");
            let _ = std::fs::remove_file(&path);
            return None;
        }
        tracing::info!(path = %path.display(), "canvas QA driver listening");
        Some(Self { rx, path })
    }

    #[cfg(not(unix))]
    pub(crate) fn from_env(_proxy: EventLoopProxy) -> Option<Self> {
        None
    }

    pub(crate) fn try_recv(&self) -> Option<QaRequest> {
        self.rx.try_recv().ok()
    }
}

#[cfg(unix)]
impl Drop for QaDriver {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
