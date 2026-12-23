//! Outline CLI (`otl`) library: UX layer over the generic `engine` crate.

#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("otl supports macOS and Linux only");

pub mod auth;
pub mod browser;
pub mod cli;
pub mod commands;
pub mod config;
pub mod errors;
pub mod exit;
pub mod export;
pub mod failure;
pub mod fields;
pub mod ops;
pub mod pager;
pub mod paging;
pub mod render;
pub mod session;
pub mod spec;
pub mod stdio;
pub mod text;

mod user_dirs;
