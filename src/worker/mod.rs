//! Worker automation: PR maintenance pipeline, upstream sync and repository
//! operations, ported from the Node worker into the same binary.

pub mod cli;
pub mod deps;
pub mod discord;
pub mod env;
pub mod git;
pub mod github;
pub mod hermes_agent;
pub mod lock;
pub mod ops;
pub mod ops_webhook;
pub mod pr;
pub mod proc;
pub mod report;
pub mod state;
pub mod sync;
pub mod templates;
