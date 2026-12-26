//! Conversations of agent Terminals (`session.subscribe`) that windows follow. A connection has
//! one subscription per Terminal, and a new one replaces the earlier, so everybody who follows
//! the same Terminal over one connection shares it and is told of each reset.

use crate::HostError;
use ottiri_protocol::msg::{ChatEntry, SessionPage};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

pub const UNSUPPORTED: &str = "this Host does not show conversations; use the terminal";
pub const REPLIES_UNSUPPORTED: &str = "this Host does not take replies here; use the terminal";

/// The newest page of a new generation (`reset`), or entries added to generation `gen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationUpdate {
    pub gen: u64,
    pub reset: bool,
    /// The agent session shown; none while the Terminal has none linked.
    pub session: Option<String>,
    pub items: Vec<ChatEntry>,
    /// Only with a reset: where the next older page starts.
    pub before: Option<u64>,
}

impl From<SessionPage> for ConversationUpdate {
    fn from(page: SessionPage) -> Self {
        Self {
            gen: page.gen,
            reset: true,
            session: page.session,
            items: page.items,
            before: page.before,
        }
    }
}

/// Called on the connection's reader thread, in the order of the wire: it must not block.
pub trait ConversationSink: Send + Sync {
    /// `false`: gone, and followed no more.
    fn update(&self, update: &ConversationUpdate) -> bool;
    /// The subscription ended without being asked to (the connection closed). Follow again.
    fn ended(&self);
}

pub(crate) struct Follower {
    pub sink: Arc<dyn ConversationSink>,
    /// Whether the connection still serves what the follower asked for.
    pub target: Option<crate::handle::IdentityTarget>,
}

/// Terminal -> who follows it.
#[derive(Default)]
pub(crate) struct Followers(HashMap<Uuid, HashMap<Uuid, Follower>>);

impl Followers {
    pub fn add(&mut self, terminal: Uuid, id: Uuid, follower: Follower) {
        self.0.entry(terminal).or_default().insert(id, follower);
    }
    /// Whether `id` was there, and was the last one of its Terminal.
    pub fn remove(&mut self, terminal: Uuid, id: Uuid) -> bool {
        let Some(all) = self.0.get_mut(&terminal) else {
            return false;
        };
        let removed = all.remove(&id).is_some();
        let last = all.is_empty();
        if last {
            self.0.remove(&terminal);
        }
        removed && last
    }
    /// Whether nobody is left who wants `terminal`.
    pub fn deliver(
        &mut self,
        terminal: Uuid,
        update: &ConversationUpdate,
        serves: impl Fn(&crate::handle::IdentityTarget) -> bool,
    ) -> bool {
        let Some(all) = self.0.get_mut(&terminal) else {
            return false;
        };
        all.retain(|_, follower| {
            if follower.target.as_ref().is_none_or(&serves) {
                return follower.sink.update(update);
            }
            follower.sink.ended();
            false
        });
        let last = all.is_empty();
        if last {
            self.0.remove(&terminal);
        }
        last
    }
    /// The subscription of one Terminal can no longer be trusted: all of its followers start over.
    pub fn end_one(&mut self, terminal: Uuid) {
        for follower in self.0.remove(&terminal).into_iter().flatten() {
            follower.1.sink.ended();
        }
    }
    /// The connection is gone, and every subscription with it.
    pub fn end(&mut self) {
        for (_, all) in self.0.drain() {
            for follower in all.into_values() {
                follower.sink.ended();
            }
        }
    }
}

pub(crate) fn unreadable(e: serde_json::Error) -> HostError {
    HostError::remote(format!("the Host's conversation is unreadable: {e}"))
}
