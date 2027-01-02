//! Operational access without exposing the elected owner's private Relay handle.
use crate::handle::InputTarget;
use crate::ring::broker::BrokerHostProxy;
use crate::RightsError;
use crate::{HostConfig, HostError, HostHandle, HostSnapshot, HostStatus, TermSink, Waiter};
use ottiri_protocol::agent_control::{RightsChange, TerminalRights};
use ottiri_protocol::msg::{OpenReply, OpenSpec, TerminalInfo};
use ottiri_protocol::typing::Stroke;
use serde_json::{Map, Value};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub enum HostAccess {
    Direct(Arc<HostHandle>),
    Broker(BrokerHostProxy),
}
macro_rules! delegate {
    ($self:ident, $method:ident $(, $arg:expr)*) => { match $self { Self::Direct(h) => h.$method($($arg),*), Self::Broker(h) => h.$method($($arg),*) } };
}
impl HostAccess {
    pub fn id(&self) -> &str {
        delegate!(self, id)
    }
    pub fn status(&self) -> HostStatus {
        self.snapshot().status
    }
    pub fn snapshot(&self) -> HostSnapshot {
        match self {
            Self::Direct(h) => h.access_snapshot(),
            Self::Broker(h) => h.snapshot(),
        }
    }
    pub fn terminals(&self) -> Option<Vec<TerminalInfo>> {
        delegate!(self, terminals)
    }
    pub fn link_generation(&self) -> u64 {
        self.status().link_generation
    }
    pub fn saved_config(&self) -> Option<HostConfig> {
        match self {
            Self::Direct(h) => h.saved_config(),
            Self::Broker(_) => None,
        }
    }
    pub fn call(&self, method: String, params: Value, w: Waiter) {
        delegate!(self, call, method, params, w)
    }
    pub fn term_open(
        &self,
        spec: OpenSpec,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<OpenReply, HostError>) + Send>,
    ) {
        match self {
            Self::Direct(h) => h.access_term_open(h.direct_viewer(), spec, sink, w),
            Self::Broker(h) => h.term_open(spec, sink, w),
        }
    }
    pub fn term_attach(
        &self,
        terminal: Uuid,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<Option<i32>, HostError>) + Send>,
    ) {
        match self {
            Self::Direct(h) => h.access_term_attach(h.direct_viewer(), terminal, sink, w),
            Self::Broker(h) => h.term_attach(terminal, sink, w),
        }
    }
    pub fn term_detach(&self, terminal: Uuid) -> Result<(), HostError> {
        match self {
            Self::Direct(h) => h.access_term_detach(h.direct_viewer(), terminal),
            Self::Broker(h) => h.term_detach(terminal),
        }
    }
    pub fn term_input(
        &self,
        terminal: Uuid,
        data: String,
        observed: Option<Uuid>,
        typed: Option<Stroke>,
        target: Option<InputTarget>,
    ) -> Result<(), HostError> {
        match self {
            Self::Direct(h) => h
                .access_term_input(h.direct_viewer(), terminal, data, observed, typed, target)
                .map(|_| ()),
            Self::Broker(h) => h.term_input(terminal, data, observed, typed, target),
        }
    }
    /// [`Self::term_input`] for what a person typed. `refused` hears it also when the window that
    /// holds the connection refuses it later.
    pub fn term_typing(
        &self,
        terminal: Uuid,
        data: String,
        typed: Stroke,
        target: InputTarget,
        refused: impl FnOnce(HostError) + Send + 'static,
    ) {
        match self {
            Self::Direct(h) => {
                let viewer = h.direct_viewer();
                let sent =
                    h.access_term_input(viewer, terminal, data, None, Some(typed), Some(target));
                if let Err(error) = sent {
                    refused(error);
                }
            }
            Self::Broker(h) => h.term_typing(terminal, data, typed, target, refused),
        }
    }
    pub fn term_resize(&self, terminal: Uuid, cols: u16, rows: u16) -> Result<(), HostError> {
        match self {
            Self::Direct(h) => h
                .access_term_resize(h.direct_viewer(), terminal, cols, rows)
                .map(|_| ()),
            Self::Broker(h) => h.term_resize(terminal, cols, rows),
        }
    }
    /// The Terminals a person attends in this process, of this Host (`term.attended`).
    pub fn term_attended(&self, terminals: Vec<Uuid>, ttl_ms: u64) -> Result<(), HostError> {
        match self {
            Self::Direct(h) => h.term_attended(crate::handle::attendant(), terminals, ttl_ms),
            Self::Broker(h) => h.term_attended(terminals, ttl_ms),
        }
    }
    pub fn term_close(&self, terminal: Uuid, w: Waiter) {
        delegate!(self, term_close, terminal, w)
    }
    /// End it although it is persistent: a person confirmed exactly that.
    pub fn term_end_persistent(&self, terminal: Uuid, w: Waiter) {
        delegate!(self, term_end_persistent, terminal, w)
    }
    /// Stop the agent's turn ([`HostHandle::term_stop`]).
    pub fn term_stop(&self, terminal: Uuid, status_at_ms: u64, w: Waiter) {
        delegate!(self, term_stop, terminal, status_at_ms, w)
    }
    /// The user saw a notice ([`HostHandle::notice_seen`]).
    pub fn notice_seen(&self, terminal: Uuid, notice: Uuid, done: bool, w: Waiter) {
        delegate!(self, notice_seen, terminal, notice, done, w)
    }
    /// What the agent offers to call ([`HostHandle::term_commands`]).
    pub fn term_commands(&self, terminal: Uuid, w: Waiter) {
        delegate!(self, term_commands, terminal, w)
    }
    /// Counts the connections to the window that owns the connection to this Host. Each owner names
    /// its own from the start, so an [`InputTarget`] alone can look the same after a change.
    pub fn owner(&self) -> u64 {
        match self {
            Self::Direct(_) => 0,
            Self::Broker(h) => h.owner(),
        }
    }
    /// How much of it has arrived ([`HostHandle::term_typed`]).
    pub fn term_typed(&self, terminal: Uuid, writer: Uuid, w: Waiter) {
        delegate!(self, term_typed, terminal, writer, w)
    }
    /// Choose `option` of the Permission Prompt `prompt` ([`HostHandle::term_answer`]).
    pub fn term_answer(&self, terminal: Uuid, prompt: u64, option: u32, w: Waiter) {
        delegate!(self, term_answer, terminal, prompt, option, w)
    }
    /// Follow a conversation as `follower`, a new id per call
    /// ([`HostHandle::conversation_follow`]).
    pub fn conversation_follow(
        &self,
        terminal: Uuid,
        follower: Uuid,
        sink: Arc<dyn crate::ConversationSink>,
        w: Waiter,
    ) {
        delegate!(self, conversation_follow, terminal, follower, sink, w)
    }
    /// Whether conversations and replies can be asked for here at all. What the Host itself
    /// offers is in its capabilities.
    pub fn conversations(&self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Broker(h) => h.conversations(),
        }
    }
    /// Whether an agent can be stopped from here. What the Host itself offers is in its
    /// capabilities.
    pub fn stops(&self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Broker(h) => h.stops(),
        }
    }
    /// The same for [`Self::term_commands`].
    pub fn lists_commands(&self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Broker(h) => h.lists_commands(),
        }
    }
    pub fn conversation_unfollow(&self, terminal: Uuid, follower: Uuid) {
        delegate!(self, conversation_unfollow, terminal, follower)
    }
    pub fn conversation_page(&self, terminal: Uuid, gen: u64, before: u64, w: Waiter) {
        delegate!(self, conversation_page, terminal, gen, before, w)
    }
    /// Reply to an agent ([`HostHandle::reply_submit`]).
    pub fn reply_submit(
        &self,
        terminal: Uuid,
        reply: Uuid,
        text: String,
        handled: Option<Uuid>,
        w: Waiter,
    ) {
        delegate!(self, reply_submit, terminal, reply, text, handled, w)
    }
    pub fn reply_status(&self, terminal: Uuid, replies: Vec<Uuid>, w: Waiter) {
        delegate!(self, reply_status, terminal, replies, w)
    }
    pub fn reply_cancel(&self, terminal: Uuid, reply: Uuid, w: Waiter) {
        delegate!(self, reply_cancel, terminal, reply, w)
    }
    pub fn term_update(
        &self,
        terminal: Uuid,
        session_id: Option<String>,
        meta: Option<Map<String, Value>>,
        w: Waiter,
    ) {
        delegate!(self, term_update, terminal, session_id, meta, w)
    }
    pub fn term_relaunch(
        &self,
        terminal: Uuid,
        skip: Option<bool>,
        startup_parameters: Option<Vec<String>>,
        w: Box<dyn FnOnce(Result<Option<u32>, HostError>) + Send>,
    ) {
        delegate!(self, term_relaunch, terminal, skip, startup_parameters, w)
    }
    /// `term.rights` on the direct link or through the broker owner. Both routes answer the
    /// same [`RightsError`]: a Daemon refusal carries the Daemon's code.
    pub fn term_rights(
        &self,
        terminal: Uuid,
        change: RightsChange,
        w: Box<dyn FnOnce(Result<TerminalRights, RightsError>) + Send>,
    ) {
        let w: Box<dyn FnOnce(Result<TerminalRights, HostError>) + Send> =
            Box::new(move |r| w(r.map_err(RightsError::from_host)));
        delegate!(self, term_rights, terminal, change, w)
    }
    /// `ring.control` on the direct link or through the broker owner: the Daemon's
    /// answer as JSON; refusals read like [`Self::term_rights`]'s.
    pub fn ring_control(
        &self,
        change: ottiri_protocol::peer::ControlChange,
        w: Box<dyn FnOnce(Result<Value, RightsError>) + Send>,
    ) {
        let w: Box<dyn FnOnce(Result<Value, HostError>) + Send> =
            Box::new(move |r| w(r.map_err(RightsError::from_host)));
        delegate!(self, ring_control, change, w)
    }
    /// `term.rights.read` on the direct link or through the broker owner: the
    /// authoritative read of one Terminal's rights; refusals read like [`Self::term_rights`]'s.
    pub fn term_rights_read(
        &self,
        terminal: Uuid,
        w: Box<dyn FnOnce(Result<ottiri_protocol::peer::RightsRead, RightsError>) + Send>,
    ) {
        let w: Box<dyn FnOnce(Result<Value, HostError>) + Send> = Box::new(move |r| {
            w(r.map_err(RightsError::from_host).and_then(|v| {
                serde_json::from_value(v).map_err(|e| RightsError {
                    code: "failed".into(),
                    message: format!("unreadable term.rights.read answer: {e}"),
                })
            }))
        });
        delegate!(self, term_rights_read, terminal, w)
    }
    /// `term.control.removed` on the direct link or through the broker owner: answers
    /// whether the owed removal was cleared; refusals read like [`Self::term_rights`]'s.
    pub fn term_control_removed(
        &self,
        terminal: Uuid,
        host: String,
        generation: u64,
        w: Box<dyn FnOnce(Result<bool, RightsError>) + Send>,
    ) {
        let w: Box<dyn FnOnce(Result<Value, HostError>) + Send> = Box::new(move |r| {
            w(r.map_err(RightsError::from_host)
                .map(|v| v.get("cleared").and_then(Value::as_bool).unwrap_or(false)))
        });
        delegate!(self, term_control_removed, terminal, host, generation, w)
    }
    /// `term.control.sent` on the direct link or through the broker owner: `Ok(())` when the
    /// holder's Host registered the destination; refusals read like [`Self::term_rights`]'s.
    pub fn term_control_sent(
        &self,
        terminal: Uuid,
        host: String,
        generation: u64,
        w: Box<dyn FnOnce(Result<(), RightsError>) + Send>,
    ) {
        let w: Box<dyn FnOnce(Result<Value, HostError>) + Send> =
            Box::new(move |r| w(r.map_err(RightsError::from_host).map(|_| ())));
        delegate!(self, term_control_sent, terminal, host, generation, w)
    }
    pub fn watch(&self, ttl: std::time::Duration) {
        delegate!(self, watch, ttl)
    }
    pub fn kick(&self) {
        delegate!(self, kick)
    }
}
