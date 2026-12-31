//! Marzban's Telegram features for the Rust panel.
//!
//! * [`Bot`]: the admin bot (menus, user management, `/user`, public `/usage`).
//! * [`Notifier`]: event reports (created, modified, expired, login, ...).
//! * [`backup`]: zip the panel data and MySQL dump and send it to a chat on a cron schedule.
//!
//! The panel core plugs in by implementing [`Panel`]. This crate never writes the
//! panel database or talks to Xray itself.

pub mod api;
pub mod backup;
pub mod bot;
pub mod config;
pub mod cron;
pub mod database;
pub mod format;
pub mod panel;
pub mod report;

pub use api::BotApi;
pub use bot::Bot;
pub use config::{BackupConfig, TelegramConfig};
pub use database::{Database, MysqlDump};
pub use panel::*;
pub use report::{Actor, Notifier};
