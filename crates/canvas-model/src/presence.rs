//! Live multi-agent presence for one project: who is connected, where their cursors are, what
//! they claimed, what the human has selected, and a short broadcast feed.
//!
//! Everything here is in memory and advisory; time is passed in as milliseconds so callers
//! (and tests) control the clock. [`now_ms`] gives wall-clock time.

use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::mentions::same;
use crate::types::{
    AgentMessage, AgentPresence, AgentStatus, BoardEvent, Claim, HumanSelection, ModelError, Point,
};

/// How many broadcast messages the feed keeps.
pub const MESSAGE_CAPACITY: usize = 100;
/// How long a claim lasts when the caller does not say.
pub const DEFAULT_CLAIM_TTL_MS: u64 = 120_000;
/// Agents quiet for longer than this can be dropped with [`PresenceHub::prune_idle`].
pub const DEFAULT_IDLE_MS: u64 = 10 * 60 * 1000;
/// Longest agent name kept by [`sanitize_agent_name`].
pub const MAX_AGENT_NAME: usize = 24;

/// Vibrant, mutually distinct badge colors that read on light and dark canvases.
pub const AGENT_PALETTE: [&str; 12] = [
    "#3b82f6", // blue
    "#ef4444", // red
    "#10b981", // emerald
    "#f59e0b", // amber
    "#8b5cf6", // violet
    "#ec4899", // pink
    "#06b6d4", // cyan
    "#84cc16", // lime
    "#f97316", // orange
    "#6366f1", // indigo
    "#14b8a6", // teal
    "#d946ef", // fuchsia
];

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The same palette color for the same agent name (any case), on every run and machine.
pub fn agent_color(name: &str) -> String {
    // FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.trim().to_lowercase().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    AGENT_PALETTE[hash as usize % AGENT_PALETTE.len()].to_string()
}

/// An agent name fit to show on the canvas: letters, digits, spaces, `.`, `_` and `-` only,
/// trimmed, at most [`MAX_AGENT_NAME`] characters. `None` when nothing is left.
pub fn sanitize_agent_name(raw: &str) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .collect();
    let name: String = kept.trim().chars().take(MAX_AGENT_NAME).collect();
    let name = name.trim_end().to_string();
    (!name.is_empty()).then_some(name)
}

fn key(name: &str) -> String {
    name.to_lowercase()
}

/// Presence state for one project.
#[derive(Debug, Clone, Default)]
pub struct PresenceHub {
    agents: BTreeMap<String, AgentPresence>,
    claims: Vec<Claim>,
    selection: HumanSelection,
    messages: VecDeque<AgentMessage>,
}

impl PresenceHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// The agent's presence, created on first sight and marked seen at `now_ms`.
    pub fn upsert(&mut self, name: &str, now_ms: u64) -> &mut AgentPresence {
        let entry = self
            .agents
            .entry(key(name))
            .or_insert_with(|| AgentPresence {
                name: name.to_string(),
                color: agent_color(name),
                status: AgentStatus::Idle,
                cursor: None,
                card_id: None,
                element_selector: None,
                note: None,
                last_seen_ms: now_ms,
            });
        entry.last_seen_ms = entry.last_seen_ms.max(now_ms);
        entry
    }

    /// `agent.join`: registers (or refreshes) an agent.
    pub fn join(&mut self, name: &str, now_ms: u64) -> AgentPresence {
        self.upsert(name, now_ms).clone()
    }

    pub fn agent(&self, name: &str) -> Option<&AgentPresence> {
        self.agents.get(&key(name))
    }

    /// Every connected agent, by name.
    pub fn agents(&self) -> Vec<AgentPresence> {
        self.agents.values().cloned().collect()
    }

    /// `agent.cursor`: where the agent is looking, in world coordinates.
    pub fn set_cursor(&mut self, name: &str, cursor: Option<Point>, now_ms: u64) {
        self.upsert(name, now_ms).cursor = cursor;
    }

    /// What the agent is doing, with an optional short note ("Rewriting the hero copy").
    pub fn set_status(
        &mut self,
        name: &str,
        status: AgentStatus,
        note: Option<String>,
        now_ms: u64,
    ) {
        let agent = self.upsert(name, now_ms);
        agent.status = status;
        agent.note = note;
    }

    /// Which card (and element inside an artboard) the agent is working on.
    pub fn set_focus(
        &mut self,
        name: &str,
        card_id: Option<String>,
        element_selector: Option<String>,
        now_ms: u64,
    ) {
        let agent = self.upsert(name, now_ms);
        agent.card_id = card_id;
        agent.element_selector = element_selector;
    }

    /// Removes the agent and releases everything it claimed. `false` when it was not here.
    pub fn leave(&mut self, name: &str) -> bool {
        self.release_all(name);
        self.agents.remove(&key(name)).is_some()
    }

    /// Drops agents not seen for `idle_ms` (and their claims); returns their names.
    pub fn prune_idle(&mut self, now_ms: u64, idle_ms: u64) -> Vec<String> {
        let gone: Vec<String> = self
            .agents
            .values()
            .filter(|agent| now_ms.saturating_sub(agent.last_seen_ms) > idle_ms)
            .map(|agent| agent.name.clone())
            .collect();
        for name in &gone {
            self.leave(name);
        }
        gone
    }

    /// `agent.claim`: an advisory lease on a card, artboard or area for `ttl_ms`. The holder
    /// can renew it; another agent gets [`ModelError::ClaimHeld`] until it expires or is
    /// released.
    pub fn claim(
        &mut self,
        target_id: &str,
        agent: &str,
        note: Option<String>,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<Claim, ModelError> {
        self.prune_expired(now_ms);
        let expires_at_ms = now_ms.saturating_add(ttl_ms.max(1));
        if let Some(held) = self.claims.iter_mut().find(|c| c.target_id == target_id) {
            if !same(&held.agent, agent) {
                return Err(ModelError::ClaimHeld {
                    target_id: held.target_id.clone(),
                    agent: held.agent.clone(),
                    expires_at_ms: held.expires_at_ms,
                });
            }
            held.expires_at_ms = expires_at_ms;
            held.note = note;
            return Ok(held.clone());
        }
        let claim = Claim {
            target_id: target_id.to_string(),
            agent: agent.to_string(),
            note,
            expires_at_ms,
        };
        self.claims.push(claim.clone());
        Ok(claim)
    }

    /// `agent.release`: gives up the agent's claim on the target. `false` when the agent held
    /// none there (another agent's claim is never released).
    pub fn release(&mut self, target_id: &str, agent: &str) -> bool {
        let before = self.claims.len();
        self.claims
            .retain(|c| !(c.target_id == target_id && same(&c.agent, agent)));
        self.claims.len() != before
    }

    /// Releases every claim the agent holds; returns how many.
    pub fn release_all(&mut self, agent: &str) -> usize {
        let before = self.claims.len();
        self.claims.retain(|c| !same(&c.agent, agent));
        before - self.claims.len()
    }

    /// Drops claims that expired by `now_ms`; returns them.
    pub fn prune_expired(&mut self, now_ms: u64) -> Vec<Claim> {
        let (live, expired) = std::mem::take(&mut self.claims)
            .into_iter()
            .partition(|c| c.expires_at_ms > now_ms);
        self.claims = live;
        expired
    }

    /// Live claims held by `agent`.
    pub fn claims_for(&self, agent: &str, now_ms: u64) -> Vec<Claim> {
        self.claims
            .iter()
            .filter(|c| c.expires_at_ms > now_ms && same(&c.agent, agent))
            .cloned()
            .collect()
    }

    /// The live claim on `target_id`, if any.
    pub fn claim_on(&self, target_id: &str, now_ms: u64) -> Option<&Claim> {
        self.claims
            .iter()
            .find(|c| c.target_id == target_id && c.expires_at_ms > now_ms)
    }

    /// Every live claim.
    pub fn claims(&self, now_ms: u64) -> Vec<Claim> {
        self.claims
            .iter()
            .filter(|c| c.expires_at_ms > now_ms)
            .cloned()
            .collect()
    }

    /// `selection.get`: what the human has selected in the native canvas.
    pub fn selection(&self) -> &HumanSelection {
        &self.selection
    }

    /// `selection.set`: called by the native UI whenever the human's selection changes.
    pub fn set_selection(&mut self, selection: HumanSelection) {
        self.selection = selection;
    }

    /// `agent.broadcast`: posts a message to the shared feed, which keeps the last
    /// [`MESSAGE_CAPACITY`].
    pub fn broadcast(
        &mut self,
        agent: &str,
        text: &str,
        card_id: Option<String>,
        now_ms: u64,
    ) -> AgentMessage {
        let message = AgentMessage {
            id: uuid::Uuid::new_v4().to_string(),
            agent: agent.to_string(),
            text: text.to_string(),
            card_id,
            timestamp_ms: now_ms,
        };
        if self.messages.len() == MESSAGE_CAPACITY {
            self.messages.pop_front();
        }
        self.messages.push_back(message.clone());
        message
    }

    /// The feed, oldest first.
    pub fn messages(&self) -> impl DoubleEndedIterator<Item = &AgentMessage> + '_ {
        self.messages.iter()
    }

    /// Messages posted after `timestamp_ms`, oldest first.
    pub fn messages_since(&self, timestamp_ms: u64) -> Vec<AgentMessage> {
        self.messages
            .iter()
            .filter(|m| m.timestamp_ms > timestamp_ms)
            .cloned()
            .collect()
    }

    /// The `presence` SSE event: every agent and every live claim.
    pub fn presence_event(&self, project: &str, now_ms: u64) -> BoardEvent {
        BoardEvent::Presence {
            project: project.to_string(),
            agents: self.agents(),
            claims: self.claims(now_ms),
        }
    }
}
