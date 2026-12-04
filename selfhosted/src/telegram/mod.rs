//! Telegram: rendering of core state as HTML messages with inline keyboards, and their delivery through the bot's
//! Bot API calls, as in cloud/src/telegram/. Uses `crate::core`, `crate::runtime` and `crate::shared` only, never
//! another integration.
pub mod admin;
pub mod api;
pub mod app;
pub mod cards;
pub mod client;
pub mod commands;
pub mod connect;
pub mod deliver;
pub mod digest;
pub mod gate;
pub mod health;
pub mod intents;
pub mod interactions;
pub mod names;
pub mod notify;
pub mod people;
pub mod render;
pub mod setup;
pub mod store;
pub mod text;
pub mod webhook;
