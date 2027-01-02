//! The core of Ottiri: everything the Desktop and the Host share.

pub mod agent_context;
pub mod agent_status;
pub mod agent_surface;
pub mod agents;
pub mod antigravity;
pub mod artifacts;
pub mod background;
pub mod chat;
pub mod claude;
pub mod codex;
pub mod commands;
pub mod companion_policy;
pub mod ctx;
pub mod cursor;
pub mod daemon_store;
pub mod dispatch;
pub mod files;
pub mod git;
pub mod last_line;
pub mod launch;
pub mod letters;
pub mod local_ipc;
pub mod log_file;
pub mod memories;
pub mod open_url;
pub mod opencode;
pub mod past;
pub mod paths;
pub mod pi;
pub mod prompt;
pub mod script;
pub mod sessions;
pub mod skills;
pub mod startup_params;
pub mod state_root;
pub mod stats;
pub mod steps;
pub mod terminal;
pub mod text_projection;
pub mod time;
pub mod transfer;
mod turn;

#[cfg(test)]
pub(crate) mod testutil;

pub use ctx::HostCtx;
pub use dispatch::{dispatch, METHODS};
pub use launch::{
    check_startup_parameters, first_message_args, plan_command, plan_command_agent,
    plan_command_first, plan_command_with, relaunch_spec, AgentSurface, CommandPlan, LaunchSpec,
    RelaunchChange, FIRST_MESSAGE_MAX_BYTES,
};
pub use ottiri_profile::{state_dir, STATE_FOLDER};
