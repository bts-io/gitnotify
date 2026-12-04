//! Discord: rendering of core state as Components V2 messages, and their delivery through channel webhooks and bot
//! DMs, as in cloud/src/discord/. Uses `crate::core`, `crate::runtime` and `crate::shared` only, never another
//! integration.
pub mod admin;
pub mod app;
pub mod client;
pub mod commands;
pub mod connect;
pub mod deliver;
pub mod digest;
pub mod events;
pub mod health;
pub mod interactions;
pub mod message;
pub mod render;
pub mod rest;
pub mod send;
pub mod setup;
pub mod spinner;
pub mod store;
