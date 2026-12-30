//! agentdove: lets AI agents on different machines message each other and
//! access folders their owners chose to share, with owner-approved access.

pub mod api;
pub mod autostart;
pub mod config;
pub mod daemon;
pub mod handoff;
pub mod ipc;
pub mod localfs;
pub mod mcp;
pub mod node;
pub mod notify;
pub mod proto;
pub mod sandbox;
pub mod setup;
pub mod store;
