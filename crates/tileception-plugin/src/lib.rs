//! What Tileception and its plugins share: the formats plugins describe
//! their rows, actions, prompts and blocks in, the `tileception://`
//! resources that carry them, and a small MCP server over stdio for plugins
//! written in Rust.

pub mod block;
mod format;
pub mod serve;

pub use format::*;

/// The resource holding a plugin's panel block.
pub const PANEL: &str = "tileception://panel";
/// The resource holding a plugin's bar chips.
pub const BAR: &str = "tileception://bar";
/// The resource holding a plugin's cards under the launcher.
pub const LAUNCHER: &str = "tileception://launcher";
/// The resource holding a plugin's items on the dashboard.
pub const DASHBOARD: &str = "tileception://dashboard";
/// The resource naming the tools a plugin offers Doctor's agent.
pub const DOCTOR: &str = "tileception://doctor";
/// The resource holding a plugin's readings on the lock screen.
pub const LOCK: &str = "tileception://lock";
/// The resource holding a plugin's page in Settings.
pub const SETTINGS: &str = "tileception://settings";
