//! The Desktop's side of the Ring: its keys and the Roster it signs, kept in one
//! private file ([`store`]), and its Relay connection, through which Settings → Mobile shows
//! the Ring's members ([`desktop::DesktopRing`]). [`recognize`] matches the configured Hosts
//! with those members.

pub mod administration;
pub mod adoption;
pub mod agent_admin;
pub mod broker;
pub(crate) mod broker_ipc;
pub mod companion_ipc;
pub mod desktop;
pub(crate) mod dial;
pub mod hosts;
mod recognize;
pub mod store;

pub use adoption::MembershipState;
pub use desktop::{
    AdoptionTestHook, AdoptionTestPoint, ConfiguredHosts, DesktopRing, DesktopRingConfig,
    LocalIdentity, MemberView, PairingEvent, PairingObserver, PhoneOffer, PresenceView,
    RingObserver, RingView, MEMBERSHIP_BUSY, REMOVE_CONFLICT, REMOVE_OFFLINE, REMOVE_UNCERTAIN,
};
pub use recognize::recognize;
pub use store::HostMember;

/// The Hosted Relay, preset when a Ring is created (defined in `ottiri-protocol`).
pub use ottiri_protocol::ring::url::HOSTED_RELAY_URL;
