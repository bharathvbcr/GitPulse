// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What caused a ledger event, kept in its `detail_json`.
//!
//! `"caused_by": ["handoff:ho-1", "msg:m-7"]`. The event contract leaves `detail_json` open, so this
//! needs no new column, and it follows the row through a consolidation of the ledger. The thing a
//! link names may be gone (the bus keeps 256 messages, old ledger rows are pruned): a reader reports
//! such a link as unresolved, never as "no cause".

use serde_json::{json, Value};

/// The `detail_json` member that holds the links.
pub const CAUSED_BY_KEY: &str = "caused_by";
/// How many links were left out, when there were more than [`MAX_LINKS`].
const DROPPED_KEY: &str = "caused_by_dropped";
/// Most links one event keeps.
pub const MAX_LINKS: usize = 4;
/// Longest id of a link.
pub const MAX_ID_BYTES: usize = 160;
/// Most bytes the member takes as JSON.
pub const MAX_LINKS_BYTES: usize = MAX_LINKS * (MAX_ID_BYTES + 16) + 2;

/// What a link names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinkKind {
    /// A message on the agent bus, by `msg_id`.
    Message,
    Handoff,
    /// A statement an agent made in a handoff or a result.
    Statement,
    /// A step of a campaign: `<campaign>/<step>`.
    CampaignNode,
    /// An agent session.
    Session,
    /// A turn of a session, by the host's prompt id.
    Prompt,
    /// One tool call, by the host's id for it.
    ToolCall,
    /// Another ledger event, by ulid.
    Event,
}

impl LinkKind {
    const ALL: [Self; 8] = [
        Self::Message,
        Self::Handoff,
        Self::Statement,
        Self::CampaignNode,
        Self::Session,
        Self::Prompt,
        Self::ToolCall,
        Self::Event,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Message => "msg",
            Self::Handoff => "handoff",
            Self::Statement => "statement",
            Self::CampaignNode => "campaign",
            Self::Session => "session",
            Self::Prompt => "prompt",
            Self::ToolCall => "tool",
            Self::Event => "event",
        }
    }
}

/// One cause: a kind and the id it has in its own store.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Link {
    pub kind: LinkKind,
    pub id: String,
}

impl Link {
    /// `None` for an id that is empty, over-long or not printable ASCII without quotes or spaces.
    #[must_use]
    pub fn new(kind: LinkKind, id: &str) -> Option<Self> {
        let fits = !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id
                .bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'<' | b'>'));
        fits.then(|| Self {
            kind,
            id: id.to_string(),
        })
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (kind, id) = text.split_once(':')?;
        let kind = LinkKind::ALL.into_iter().find(|k| k.as_str() == kind)?;
        Self::new(kind, id)
    }
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.id)
    }
}

/// Puts `links` in `detail`, which has to be an object. Repeats are dropped; past [`MAX_LINKS`] the
/// first ones are kept and the rest are counted.
pub fn attach(detail: &mut Value, links: &[Link]) {
    let Some(object) = detail.as_object_mut() else {
        return;
    };
    let mut kept: Vec<&Link> = Vec::new();
    for link in links {
        if !kept.contains(&link) {
            kept.push(link);
        }
    }
    if kept.is_empty() {
        return;
    }
    let dropped = kept.len().saturating_sub(MAX_LINKS);
    kept.truncate(MAX_LINKS);
    let texts: Vec<String> = kept.iter().map(ToString::to_string).collect();
    object.insert(CAUSED_BY_KEY.into(), json!(texts));
    if dropped > 0 {
        object.insert(DROPPED_KEY.into(), json!(dropped));
    }
}

/// The links of a ledger event's `detail_json`, and how many were left out when it was written.
/// An entry that cannot be read counts as left out.
#[must_use]
pub fn read(detail: &Value) -> (Vec<Link>, u64) {
    let mut dropped = detail.get(DROPPED_KEY).and_then(Value::as_u64).unwrap_or(0);
    let mut links = Vec::new();
    for entry in detail
        .get(CAUSED_BY_KEY)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match entry.as_str().and_then(Link::parse) {
            Some(link) if links.len() < MAX_LINKS => links.push(link),
            _ => dropped = dropped.saturating_add(1),
        }
    }
    (links, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_bounded_counted_and_read_back() {
        let links: Vec<Link> = (0..6)
            .map(|i| Link::new(LinkKind::Message, &format!("m-{i}")).unwrap())
            .chain(Link::new(LinkKind::Message, "m-0"))
            .collect();
        let mut detail = json!({ "tool": "Bash" });
        attach(&mut detail, &links);
        let (read_back, dropped) = read(&detail);
        assert_eq!(read_back, links[..MAX_LINKS]);
        assert_eq!(dropped, 2);

        let widest = Link::new(LinkKind::CampaignNode, &"x".repeat(MAX_ID_BYTES)).unwrap();
        assert!(widest.to_string().len() + 3 <= MAX_ID_BYTES + 16);
        let mut plain = json!({});
        attach(&mut plain, &[]);
        assert_eq!(plain, json!({}));
    }

    #[test]
    fn a_link_that_cannot_be_read_is_counted_not_hidden() {
        assert!(Link::new(LinkKind::Handoff, "a b").is_none());
        assert!(Link::new(LinkKind::Handoff, "").is_none());
        assert!(Link::parse("nonsense:1").is_none());
        let (links, dropped) = read(&json!({ "caused_by": ["msg:ok", "nonsense:1", 4] }));
        assert_eq!(links.len(), 1);
        assert_eq!(dropped, 2);
    }
}
