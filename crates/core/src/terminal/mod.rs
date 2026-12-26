//! Terminal helpers shared by hosts that keep Terminals alive across connections: the replay
//! buffer and the persisted Terminal list. Command building lives in [`crate::launch`].

pub mod replay;
pub mod state;
