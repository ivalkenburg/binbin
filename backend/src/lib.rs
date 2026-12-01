pub mod auth;
pub mod cli;
pub mod config;
pub mod db;
pub mod logging;
pub mod shares;
pub mod storage;
pub mod web;

pub const VERSION: &str = match option_env!("BINBIN_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};
