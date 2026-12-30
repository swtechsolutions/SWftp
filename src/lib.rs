//! SWftp: a modern FTP / FTPS / SFTP / S3 client.
//!
//! The crate is split into a protocol + transfer engine (`remote`, `session`,
//! `transfer`, `backend`, `config`) that has no UI dependency beyond an
//! `egui::Context` used to request repaints, and the egui front-end (`app`, `ui`).

pub mod about;
pub mod app;
pub mod backend;
pub mod cli;
pub mod config;
pub mod exclude;
pub mod graphics;
pub mod icon;
pub mod local;
pub mod model;
pub mod os_drop;
pub mod remote;
pub mod session;
pub mod sync;
pub mod sync_run;
pub mod transfer;
pub mod ui;
pub mod update;
pub mod util;
