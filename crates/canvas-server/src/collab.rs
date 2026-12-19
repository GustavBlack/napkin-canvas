//! Real-time multi-project collaboration hub.
//!
//! Each project gets a [`ProjectHub`]: the live [`PresenceHub`] (agents, cursors, claims, the
//! person's selection, broadcast feed), a monotonic event sequence with a coalescing ring
//! buffer, a `broadcast` channel for SSE subscribers and the embedded native app, and a
//! [`Notify`] that wakes every `events.wait` / `mention.wait` long-poll the instant something
//! is published.
//!
//! The ring keeps every `artboard_reloaded` and `broadcast` event (up to
//! [`EVENT_RING_CAPACITY`]) but only the newest `board`, `presence` and `selection` snapshot:
//! a waiter that missed three board saves only needs the current board.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use canvas_model::{
    AgentMessage, AgentPresence, Board, BoardEvent, Claim, HumanSelection, PresenceHub, areas,
    now_ms,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, broadcast};
use tokio::time::Instant;

/// Events kept for `events.wait` / SSE `Last-Event-ID` replay.
pub const EVENT_RING_CAPACITY: usize = 1024;
/// Capacity of each project's live broadcast channel.
pub const BROADCAST_CAPACITY: usize = 1024;
/// Agents not seen for this long are dropped (with their claims).
pub const IDLE_AGENT_MS: u64 = 10 * 60 * 1000;
/// Event types a waiter can filter on.
pub const EVENT_TYPES: &[&str] = &[
    "board",
    "artboard_reloaded",
    "presence",
    "selection",
    "broadcast",
];

/// An event and its position in the project's sequence.
pub type SequencedEvent = (u64, BoardEvent);

/// The `type` tag of an event as it appears on the wire.
pub fn event_type(event: &BoardEvent) -> &'static str {
    match event {
        BoardEvent::Board { .. } => "board",
        BoardEvent::ArtboardReloaded { .. } => "artboard_reloaded",
        BoardEvent::Presence { .. } => "presence",
        BoardEvent::Selection { .. } => "selection",
        BoardEvent::Broadcast { .. } => "broadcast",
        BoardEvent::Ping { .. } => "ping",
    }
}

/// An event as JSON with its sequence number: `{"seq": 7, "type": "presence", ...}`.
pub fn event_json(seq: u64, event: &BoardEvent) -> Value {
    let mut value = serde_json::to_value(event).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.insert("seq".into(), Value::from(seq));
    }
    value
}

/// Result of [`ProjectHub::wait_events`] (`events.wait`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventWaitOutput {
    pub events: Vec<Value>,
    /// Pass as `since` on the next call.
    pub next: u64,
    pub timed_out: bool,
}

struct HubState {
    presence: PresenceHub,
    ring: VecDeque<SequencedEvent>,
    seq: u64,
}

/// Presence + event stream for one project.
pub struct ProjectHub {
    project: String,
    state: Mutex<HubState>,
    events: broadcast::Sender<SequencedEvent>,
    notify: Notify,
}

impl std::fmt::Debug for ProjectHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectHub")
            .field("project", &self.project)
            .field("seq", &self.seq())
            .finish_non_exhaustive()
    }
}

/// What other agents can see of the presence state (everything but `last_seen_ms`).
fn visible(presence: &PresenceHub, now: u64) -> (Vec<AgentPresence>, Vec<Claim>) {
    let agents = presence
        .agents()
        .into_iter()
        .map(|mut agent| {
            agent.last_seen_ms = 0;
            agent
        })
        .collect();
    (agents, presence.claims(now))
}

/// Whether a newer event of the same kind makes `old` irrelevant to late readers.
fn supersedes(new: &BoardEvent, old: &BoardEvent) -> bool {
    matches!(
        (new, old),
        (BoardEvent::Board { .. }, BoardEvent::Board { .. })
            | (BoardEvent::Presence { .. }, BoardEvent::Presence { .. })
            | (BoardEvent::Selection { .. }, BoardEvent::Selection { .. })
    )
}

fn matches_types(event: &BoardEvent, types: &[String]) -> bool {
    types.is_empty() || types.iter().any(|t| t == event_type(event))
}

impl ProjectHub {
    pub fn new(project: impl Into<String>) -> Self {
        let (events, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            project: project.into(),
            state: Mutex::new(HubState {
                presence: PresenceHub::new(),
                ring: VecDeque::new(),
                seq: 0,
            }),
            events,
            notify: Notify::new(),
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The sequence number of the newest event (0 before the first).
    pub fn seq(&self) -> u64 {
        self.lock().seq
    }

    /// Live events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<SequencedEvent> {
        self.events.subscribe()
    }

    /// Resolves the next time anything is published (create it *before* checking state).
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }

    /// Sequences `event`, records it in the ring, fans it out and wakes every waiter.
    /// `ping` events are sent live only and get sequence 0.
    pub fn publish(&self, event: BoardEvent) -> u64 {
        if matches!(event, BoardEvent::Ping { .. }) {
            let _ = self.events.send((0, event));
            return 0;
        }
        let seq = {
            let mut state = self.lock();
            let seq = Self::record(&mut state, event.clone());
            // Sent under the lock so subscribers always see events in sequence order.
            let _ = self.events.send((seq, event));
            seq
        };
        self.notify.notify_waiters();
        seq
    }

    fn record(state: &mut HubState, event: BoardEvent) -> u64 {
        state.seq += 1;
        let seq = state.seq;
        state.ring.retain(|(_, old)| !supersedes(&event, old));
        if state.ring.len() >= EVENT_RING_CAPACITY {
            state.ring.pop_front();
        }
        state.ring.push_back((seq, event));
        seq
    }

    /// Ring events after `since` whose type is in `types` (all when empty), and the sequence
    /// number to resume from.
    pub fn events_since(&self, since: u64, types: &[String]) -> (Vec<SequencedEvent>, u64) {
        let state = self.lock();
        let since = if since > state.seq { 0 } else { since };
        let events = state
            .ring
            .iter()
            .filter(|(seq, event)| *seq > since && matches_types(event, types))
            .cloned()
            .collect();
        (events, state.seq)
    }

    /// `events.wait`: returns as soon as an event newer than `since` (default: now) whose type
    /// is in `types` exists, or after `timeout` with `timed_out: true`. A `since` from before a
    /// server restart (larger than the current sequence) replays the ring.
    pub async fn wait_events(
        &self,
        since: Option<u64>,
        types: &[String],
        timeout: Duration,
    ) -> EventWaitOutput {
        let deadline = Instant::now() + timeout;
        let mut since = since.unwrap_or_else(|| self.seq());
        loop {
            let notified = self.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (events, next) = self.events_since(since, types);
            if !events.is_empty() {
                return EventWaitOutput {
                    events: events.iter().map(|(seq, e)| event_json(*seq, e)).collect(),
                    next,
                    timed_out: false,
                };
            }
            since = next;
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let (events, next) = self.events_since(since, types);
                return EventWaitOutput {
                    timed_out: events.is_empty(),
                    events: events.iter().map(|(seq, e)| event_json(*seq, e)).collect(),
                    next,
                };
            }
        }
    }

    /// Reads the presence state.
    pub fn read<T>(&self, read: impl FnOnce(&PresenceHub) -> T) -> T {
        read(&self.lock().presence)
    }

    /// Changes the presence state at the current time; publishes a `presence` event only when
    /// something other agents can see changed (not on a mere `last_seen` refresh).
    pub fn update<T>(&self, change: impl FnOnce(&mut PresenceHub, u64) -> T) -> T {
        let now = now_ms();
        let (out, event) = {
            let mut state = self.lock();
            let before = visible(&state.presence, now);
            let out = change(&mut state.presence, now);
            let after = visible(&state.presence, now);
            let event =
                (before != after).then(|| state.presence.presence_event(&self.project, now));
            (out, event)
        };
        if let Some(event) = event {
            self.publish(event);
        }
        out
    }

    /// The `presence` snapshot.
    pub fn presence_event(&self) -> BoardEvent {
        self.lock().presence.presence_event(&self.project, now_ms())
    }

    /// Every agent and every live claim.
    pub fn agents_and_claims(&self) -> (Vec<AgentPresence>, Vec<Claim>) {
        let now = now_ms();
        let state = self.lock();
        (state.presence.agents(), state.presence.claims(now))
    }

    /// The person's current selection.
    pub fn selection(&self) -> HumanSelection {
        self.lock().presence.selection().clone()
    }

    /// `selection.set`: stores the selection (stamped now) and publishes a `selection` event.
    pub fn set_selection(&self, mut selection: HumanSelection) -> HumanSelection {
        selection.updated_at_ms = now_ms();
        self.lock().presence.set_selection(selection.clone());
        self.publish(BoardEvent::Selection {
            project: self.project.clone(),
            selection: selection.clone(),
        });
        selection
    }

    /// `agent.broadcast`: posts to the feed and publishes a `broadcast` event.
    pub fn broadcast_message(
        &self,
        agent: &str,
        text: &str,
        card_id: Option<String>,
    ) -> AgentMessage {
        let message = {
            let mut state = self.lock();
            state.presence.upsert(agent, now_ms());
            state.presence.broadcast(agent, text, card_id, now_ms())
        };
        self.publish(BoardEvent::Broadcast {
            project: self.project.clone(),
            message: message.clone(),
        });
        message
    }

    /// The newest `limit` feed messages, oldest first.
    pub fn recent_messages(&self, limit: usize) -> Vec<AgentMessage> {
        let state = self.lock();
        let all: Vec<AgentMessage> = state.presence.messages().cloned().collect();
        let skip = all.len().saturating_sub(limit);
        all.into_iter().skip(skip).collect()
    }

    /// Drops expired claims and idle agents; publishes `presence` when anything went.
    pub fn maintain(&self, now: u64, idle_ms: u64) -> bool {
        let event = {
            let mut state = self.lock();
            let expired = state.presence.prune_expired(now);
            let idle = state.presence.prune_idle(now, idle_ms);
            (!expired.is_empty() || !idle.is_empty())
                .then(|| state.presence.presence_event(&self.project, now))
        };
        match event {
            Some(event) => {
                self.publish(event);
                true
            }
            None => false,
        }
    }
}

/// Every project's hub, created on first use.
#[derive(Debug, Default)]
pub struct CollabState {
    hubs: Mutex<HashMap<String, Arc<ProjectHub>>>,
}

impl CollabState {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<ProjectHub>>> {
        self.hubs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The project's hub, created when missing.
    pub fn hub(&self, project: &str) -> Arc<ProjectHub> {
        self.lock()
            .entry(project.to_string())
            .or_insert_with(|| Arc::new(ProjectHub::new(project)))
            .clone()
    }

    /// Every hub created so far.
    pub fn hubs(&self) -> Vec<Arc<ProjectHub>> {
        self.lock().values().cloned().collect()
    }

    /// Publishes `event` on the project's hub; returns its sequence number.
    pub fn publish(&self, project: &str, event: BoardEvent) -> u64 {
        self.hub(project).publish(event)
    }

    /// Publishes a `board` event (cards, edges and computed areas).
    pub fn publish_board(&self, project: &str, board: &Board) -> u64 {
        self.publish(
            project,
            BoardEvent::Board {
                project: project.to_string(),
                board: board.clone(),
                areas: areas(board),
            },
        )
    }

    /// Live events of one project.
    pub fn subscribe(&self, project: &str) -> broadcast::Receiver<SequencedEvent> {
        self.hub(project).subscribe()
    }

    /// Drops expired claims and idle agents in every project.
    pub fn maintain(&self, idle_ms: u64) {
        let now = now_ms();
        for hub in self.hubs() {
            hub.maintain(now, idle_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvas_model::AgentStatus;

    fn reload(card: &str) -> BoardEvent {
        BoardEvent::ArtboardReloaded {
            project: "p".into(),
            card_id: card.into(),
            html_path: format!("/{card}.html"),
            revision: "r".into(),
        }
    }

    #[test]
    fn ring_coalesces_snapshots_and_keeps_reloads() {
        let hub = ProjectHub::new("p");
        let collab = CollabState::new();
        let _ = collab; // CollabState is exercised in the HTTP tests.
        assert_eq!(hub.publish(reload("a")), 1);
        hub.publish(BoardEvent::Board {
            project: "p".into(),
            board: Board::default(),
            areas: vec![],
        });
        hub.publish(reload("b"));
        hub.publish(BoardEvent::Board {
            project: "p".into(),
            board: Board::default(),
            areas: vec![],
        });
        let (events, next) = hub.events_since(0, &[]);
        assert_eq!(next, 4);
        let seqs: Vec<u64> = events.iter().map(|(s, _)| *s).collect();
        assert_eq!(seqs, [1, 3, 4], "older board snapshot dropped");
        let (only, _) = hub.events_since(1, &["artboard_reloaded".to_string()]);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].0, 3);
        // A since from a previous server life replays the ring.
        assert_eq!(hub.events_since(999, &[]).0.len(), 3);
        // Pings are live-only.
        assert_eq!(hub.publish(BoardEvent::Ping { timestamp_ms: 1 }), 0);
        assert_eq!(hub.seq(), 4);
    }

    #[test]
    fn presence_events_only_on_visible_change() {
        let hub = ProjectHub::new("p");
        let mut rx = hub.subscribe();
        hub.update(|p, now| {
            p.upsert("Codex", now);
        });
        assert!(matches!(
            rx.try_recv(),
            Ok((1, BoardEvent::Presence { .. }))
        ));
        // Refreshing last_seen alone is silent.
        hub.update(|p, now| {
            p.upsert("Codex", now + 5);
        });
        assert!(rx.try_recv().is_err());
        hub.update(|p, now| p.set_status("Codex", AgentStatus::Editing, None, now));
        assert!(matches!(
            rx.try_recv(),
            Ok((2, BoardEvent::Presence { .. }))
        ));
    }

    #[tokio::test]
    async fn wait_wakes_immediately_and_times_out() {
        let hub = Arc::new(ProjectHub::new("p"));
        let waiter = {
            let hub = hub.clone();
            tokio::spawn(async move {
                hub.wait_events(None, &["broadcast".to_string()], Duration::from_secs(10))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        // A non-matching event does not wake the filtered waiter for good.
        hub.publish(reload("x"));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let started = std::time::Instant::now();
        hub.broadcast_message("Fable", "hello", None);
        let out = waiter.await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!out.timed_out);
        assert_eq!(out.events.len(), 1);
        assert_eq!(out.events[0]["type"], "broadcast");
        assert_eq!(out.events[0]["message"]["text"], "hello");
        assert_eq!(out.next, hub.seq());

        let out = hub
            .wait_events(Some(out.next), &[], Duration::from_millis(80))
            .await;
        assert!(out.timed_out && out.events.is_empty());
    }

    #[test]
    fn maintain_drops_expired_claims() {
        let hub = ProjectHub::new("p");
        hub.update(|p, now| p.claim("card", "Codex", None, 10, now))
            .unwrap();
        let mut rx = hub.subscribe();
        assert!(hub.maintain(now_ms() + 60_000, IDLE_AGENT_MS));
        assert!(matches!(
            rx.try_recv(),
            Ok((_, BoardEvent::Presence { .. }))
        ));
        assert!(hub.agents_and_claims().1.is_empty());
        assert!(!hub.maintain(now_ms() + 60_000, IDLE_AGENT_MS));
    }
}
