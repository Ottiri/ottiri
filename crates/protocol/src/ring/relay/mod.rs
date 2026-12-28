#![doc = include_str!("../../../RELAY.md")]

pub mod proposal;
pub mod wire;

#[cfg(feature = "relay-client")]
pub mod approve;
#[cfg(feature = "relay-client")]
mod client;
#[cfg(feature = "relay-client")]
pub mod connector;
#[cfg(feature = "relay-client")]
mod io;
#[cfg(feature = "relay-client")]
pub mod pair;
#[cfg(feature = "relay-client")]
pub mod remove;
#[cfg(feature = "relay-client")]
pub mod sessions;
#[cfg(feature = "relay-client")]
pub mod transport;

#[cfg(feature = "test-relay")]
pub mod contract;
#[cfg(feature = "test-relay")]
pub mod fake_gateway;
#[cfg(feature = "test-relay")]
pub mod membership_contract;
#[cfg(feature = "test-relay")]
pub mod test_relay;

#[cfg(feature = "relay-client")]
pub use client::{
    check_removal, ChainPin, DepartureClient, DepartureStatus, MemberStatus, ProposalReader,
    PushRequest, RemovalCheck, RingClient, RingClientConfig, RingEvents, RingLimits, RingTimeouts,
    Ticket, VerifiedProposal,
};
#[cfg(feature = "relay-client")]
pub use connector::{Check, Connector, ConnectorConfig, ConnectorEvents, LinkState};
pub use wire::{ByeReason, CloseReason, ErrorCode, MemberPresence, Presence};
