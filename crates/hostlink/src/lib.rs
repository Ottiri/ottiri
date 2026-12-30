//! The Desktop's client side of Remote Hosts: the ssh transport, the protocol
//! link, managed install, per-Host supervision and the attachment table. Tests drive
//! [`Manager`] against a real `ottirid`.

pub mod access;
mod action_targets;
mod attachments;
pub mod cancel;
pub mod config;
pub mod conversation;
pub mod cross_host;
pub mod cross_manager;
pub mod dial;
pub mod errors;
pub mod handle;
pub mod link;
pub mod manager;
pub mod process;
mod pulse;
pub mod ring;
pub mod ssh_config;
pub mod status;
pub mod supervisor;
pub mod transport;
pub mod version;

pub use access::HostAccess;
pub use cancel::CancelToken;
pub use config::{HostConfig, HOST_ID_PATTERN, LOCAL_HOST_ID};
pub use conversation::{ConversationSink, ConversationUpdate};
pub use dial::LocalDialer;
pub use dial::{connect_local, Connection, DialError, Dialed, Dialer, LocalStream};
pub use errors::{HostError, HostErrorCode, HostErrorHint, RightsError};
pub use handle::{HostHandle, TermSink};
pub use link::Waiter;
pub use manager::{Manager, ManagerConfig, Observer, RingAdminCall};
pub use status::{HostSnapshot, HostStatus, IncompatibleReason, StatusKind};
pub use transport::{Routes, SshTransport, Transport};
