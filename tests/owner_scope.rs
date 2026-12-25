//! Owner scope: only the accounts in `PR_AGENT_ALLOWED_OWNERS` may be acted on.
//!
//! One test on purpose: the environment is process-global, so the cases must
//! not run concurrently against each other.

use app::support::owner_scope::{
    ALLOWED_OWNERS_ENV, allowed_owners, installation_allowed, owner_allowed, repo_allowed,
};
use serde_json::json;

#[test]
fn owner_scope_defaults_to_mytheclipse_and_honours_the_env_override() {
    unsafe { std::env::remove_var(ALLOWED_OWNERS_ENV) };
    assert_eq!(allowed_owners(), vec!["mytheclipse"]);
    assert!(owner_allowed("MythEclipse"));
    assert!(owner_allowed("mytheclipse"));
    assert!(repo_allowed("MythEclipse/pr-agent-server"));
    assert!(!owner_allowed("asepharyana"));
    assert!(!repo_allowed("asepharyana/9router"));
    assert!(!owner_allowed(""));
    assert!(installation_allowed(
        &json!({ "id": 1, "account": { "login": "MythEclipse" } })
    ));
    assert!(!installation_allowed(
        &json!({ "id": 2, "account": { "login": "asepharyana" } })
    ));
    assert!(!installation_allowed(&json!({ "id": 3 })));

    // An empty value is the default, never "allow everything".
    unsafe { std::env::set_var(ALLOWED_OWNERS_ENV, "  ") };
    assert_eq!(allowed_owners(), vec!["mytheclipse"]);

    unsafe { std::env::set_var(ALLOWED_OWNERS_ENV, "MythEclipse, acme") };
    assert_eq!(allowed_owners(), vec!["mytheclipse", "acme"]);
    assert!(repo_allowed("acme/widgets"));
    assert!(!owner_allowed("asepharyana"));
    assert!(installation_allowed(
        &json!({ "id": 4, "account": { "login": "Acme" } })
    ));

    unsafe { std::env::remove_var(ALLOWED_OWNERS_ENV) };
}
