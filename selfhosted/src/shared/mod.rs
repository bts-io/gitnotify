//! Platform-neutral helpers the integrations share. May use `crate::core`, never an integration.
pub mod audit;
pub mod connect;
pub mod digest;
pub mod email;
pub mod email_render;
pub mod link;
pub mod ownership;
pub mod page;
pub mod picker;
pub mod self_revokes;
