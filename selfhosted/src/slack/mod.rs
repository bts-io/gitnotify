//! Slack: rendering of core state as Block Kit attachments, and their delivery through the bot's Web API calls, as
//! in cloud/src/slack/. Uses `crate::core`, `crate::runtime` and `crate::shared` only, never another integration.
pub mod admin;
pub mod api;
pub mod app;
pub mod blocks;
pub mod client;
pub mod commands;
pub mod connect;
pub mod deliver;
pub mod digest;
pub mod events;
pub mod gate;
pub mod health;
pub mod install;
pub mod intents;
pub mod interactions;
pub mod names;
pub mod notify;
pub mod people;
pub mod render;
pub mod setup;
pub mod store;
pub mod text;
