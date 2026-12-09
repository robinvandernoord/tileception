//! The feedback relay: takes feedback from Tileception's "Send feedback"
//! dialog and files it as a GitHub issue through a GitHub App, for people
//! without a GitHub account. The App's key lives here and nowhere else.

pub mod config;
pub mod github;
pub mod http;
pub mod rate;
pub mod server;
pub mod shots;
pub mod spam;
