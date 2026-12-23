//! `@agent` / `@Name` tags in notes and ideas.
//!
//! A person tags an agent by writing `@Name` in a note or idea; `@agent` goes to whichever
//! agent works on the board, and the first agent to pick it up keeps it, so two agents never
//! answer it twice.
//!
//! A tag with nothing beside it asks for nothing, so it is not a mention yet: that is what a
//! note holds between being pinned to an element and being written, and an agent waiting for
//! work must not be handed it.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::geometry::areas;
use crate::store::card_index;
use crate::types::{Board, Card, CardKind, Mention, MentionTarget, ModelError};

/// The tag that goes to any agent.
pub const ANYONE: &str = "agent";

/// `@Name`: a letter, then up to 23 ASCII letters, digits, `_` or `-`.
pub static TAG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@([A-Za-z][A-Za-z0-9_-]{0,23})").expect("valid tag regex"));

/// Same agent name, ignoring case.
pub fn same(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// Whether a tag `name` is addressed to `agent` (`@agent` reaches everyone).
pub fn reaches(name: &str, agent: &str) -> bool {
    same(name, ANYONE) || same(name, agent)
}

/// Every distinct tag in a note's title and text, in the order first written.
pub fn tag_names(card: &Card) -> Vec<String> {
    let said = format!(
        "{}\n{}",
        card.title.as_deref().unwrap_or(""),
        card.text.as_deref().unwrap_or("")
    );
    let mut seen = HashSet::new();
    TAG_PATTERN
        .captures_iter(&said)
        .map(|caps| caps[1].to_string())
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

/// Whether `said` holds nothing but tags (or nothing at all).
pub fn only_tags(said: &str) -> bool {
    TAG_PATTERN.replace_all(said, "").trim().is_empty()
}

/// Whether the tag `name` on this card has been answered.
pub fn is_answered(card: &Card, name: &str) -> bool {
    card.answered.iter().any(|done| same(done, name))
}

/// Whether the tag `name` on this card is `agent`'s to answer: a named tag only by that agent,
/// `@agent` by whoever picked it up first (or anyone while nobody has).
pub fn is_mine(card: &Card, name: &str, agent: &str) -> bool {
    if same(name, ANYONE) {
        card.picked
            .as_deref()
            .is_none_or(|picked| same(picked, agent))
    } else {
        same(name, agent)
    }
}

/// The tags on the board, one `Mention` per tag per note or idea. With `agent`, only the tags
/// that agent may answer; with `include_done`, answered tags too.
pub fn extract_mentions(board: &Board, agent: Option<&str>, include_done: bool) -> Vec<Mention> {
    let spaces = areas(board);
    let by_id: HashMap<&str, &Card> = board.cards.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut out = Vec::new();
    for card in board.cards.iter().filter(|card| card.kind.is_tagged()) {
        let names = tag_names(card);
        let says_something = [&card.title, &card.text]
            .into_iter()
            .flatten()
            .any(|said| !only_tags(said));
        if names.is_empty() || !says_something {
            continue;
        }
        // What the note is about: what it is wired to, what shares its sheet, and the
        // artboard it is pinned to. Other notes are conversation, not subject.
        let mut related: Vec<&str> = Vec::new();
        for edge in &board.edges {
            if edge.from == card.id {
                related.push(&edge.to);
            } else if edge.to == card.id {
                related.push(&edge.from);
            }
        }
        if let Some(group) = card.group.as_deref() {
            related.extend(
                board
                    .cards
                    .iter()
                    .filter(|other| other.group.as_deref() == Some(group))
                    .map(|other| other.id.as_str()),
            );
        }
        if let Some(pin) = &card.pin {
            related.push(&pin.artboard_id);
        }
        let mut seen = HashSet::new();
        let about: Vec<MentionTarget> = related
            .into_iter()
            .filter(|id| *id != card.id && seen.insert(*id))
            .filter_map(|id| by_id.get(id))
            .filter(|other| other.kind != CardKind::Note)
            .map(|other| MentionTarget {
                id: other.id.clone(),
                kind: other.kind,
                title: other.title.clone(),
                code: other.code.clone(),
            })
            .collect();
        let area = spaces
            .iter()
            .find(|space| space.cards.contains(&card.id))
            .map(|space| space.name.clone());
        for name in names {
            if let Some(agent) = agent
                && !(reaches(&name, agent) && is_mine(card, &name, agent))
            {
                continue;
            }
            let done = is_answered(card, &name);
            if done && !include_done {
                continue;
            }
            let picked_by = if same(&name, ANYONE) {
                card.picked.clone()
            } else {
                None
            };
            out.push(Mention {
                card_id: card.id.clone(),
                agent: name,
                title: card.title.clone(),
                text: card.text.clone().unwrap_or_default(),
                done,
                about: about.clone(),
                area: area.clone(),
                picked_by,
                pin: card.pin.clone(),
            });
        }
    }
    out
}

/// `agent`'s open tags, picking up on the way every open `@agent` tag no other agent holds
/// yet (`card.picked = agent`), so two agents never duplicate work.
pub fn claim_open_mentions(board: &mut Board, agent: &str) -> Vec<Mention> {
    let mut open = extract_mentions(board, Some(agent), false);
    for mention in &mut open {
        if same(&mention.agent, ANYONE) && mention.picked_by.is_none() {
            if let Some(card) = board.card_mut(&mention.card_id) {
                card.picked = Some(agent.to_string());
            }
            mention.picked_by = Some(agent.to_string());
        }
    }
    open
}

/// Marks every open tag on the card (`id_or_code`) that `agent` may answer as answered, and
/// returns the updated card. Fails when the card tags neither `@agent` nor `@{agent}`, when
/// another agent already picked up its `@agent` tag, or when it is already answered.
pub fn mark_answered(board: &mut Board, card_id: &str, agent: &str) -> Result<Card, ModelError> {
    let index = card_index(board, card_id)?;
    let card = &mut board.cards[index];
    let kind = format!("{:?}", card.kind).to_lowercase();
    let said: Vec<String> = if card.kind.is_tagged() {
        tag_names(card)
            .into_iter()
            .filter(|name| reaches(name, agent))
            .collect()
    } else {
        Vec::new()
    };
    if said.is_empty() {
        return Err(ModelError::Mention(format!(
            "That {kind} does not tag @agent or @{agent}"
        )));
    }
    let own: Vec<String> = said
        .into_iter()
        .filter(|name| is_mine(card, name, agent))
        .collect();
    if own.is_empty() {
        let holder = card.picked.clone().unwrap_or_default();
        return Err(ModelError::Mention(format!(
            "{holder} already picked up the @agent tag on that {kind}"
        )));
    }
    let open: Vec<String> = own
        .into_iter()
        .filter(|name| !is_answered(card, name))
        .collect();
    if open.is_empty() {
        return Err(ModelError::Mention(format!(
            "That {kind} is already answered"
        )));
    }
    if open.iter().any(|name| same(name, ANYONE)) && card.picked.is_none() {
        card.picked = Some(agent.to_string());
    }
    card.answered.extend(open);
    Ok(card.clone())
}
