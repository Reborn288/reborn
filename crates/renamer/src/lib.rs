//! «Renombrador multimedia» (local movie / TV episode renaming that follows
//! tinyMediaManager 3.1.18 with Palantir's settings) and the «Subir» list
//! built on it. Shared by the desktop app, the web interface and the CLI:
//! each of them only adds its own way of calling these operations.

pub mod addons;
pub mod fsops;
pub mod history;
pub mod jmte;
pub mod lang;
pub mod links;
pub mod mediainfo;
#[cfg(test)]
mod mock_tests;
pub mod naming;
pub mod parse;
pub mod preview;
pub mod providers;
pub mod roots;
pub mod saved_addons;
pub mod service;
pub mod session;
pub mod upload;

pub(crate) use reborn_media::cached_regex;
pub use service::{RenamerState, Snapshot};
