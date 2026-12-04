//! GitNotify core: GitHub events to PR and run state, incidents and digests. Platform neutral. Nothing here
//! imports the shared helpers or an integration.
pub mod digest;
pub mod github;
pub mod incidents;
pub mod installations;
pub mod jsmap;
pub mod pr;
pub mod route;
pub mod run;
pub mod schedule;
pub mod store;
pub mod text;
pub mod time;
pub mod types;
