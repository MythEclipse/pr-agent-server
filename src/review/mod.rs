//! PR review pipeline domain: diff processing, prompts, YAML parsing,
//! markdown rendering, token budgeting and the review/describe/improve tools.

pub mod diff;
pub mod markdown;
pub mod prompts;
pub mod template;
pub mod token;
pub mod tools;
pub mod yaml;
