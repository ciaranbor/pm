#![allow(
    clippy::disallowed_methods,
    reason = "clippy.toml lists what only tests/ may not call"
)]
pub mod bounded;
pub mod commands;
pub mod editor;
pub mod error;
pub mod fs_utils;
pub mod gh;
pub mod git;
pub mod harness;
pub mod hash;
pub mod hooks;
pub mod keychain;
pub mod launchd;
pub mod messages;
pub mod notice;
pub mod orphan;
pub mod path_utils;
pub mod process;
pub mod state;
pub mod tailscale;
pub mod tar;
pub mod term;
#[cfg(test)]
pub mod testing;
pub mod text;
pub mod tmux;
pub mod version;
