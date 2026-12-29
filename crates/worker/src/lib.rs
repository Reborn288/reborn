//! Worker runtime shared by the CLI, the desktop app and the Docker image.
//!
//! * [`config`]: non-secret settings (JSON, owner-only permissions).
//! * [`secrets`]: OS keyring, environment and explicitly selected secret files.
//! * [`schedule`]: breaks, daily quotas, allowed hours (persisted counters).
//! * [`runner`]: standalone transfers (link → NZB + private manifest).

mod after;
pub mod browser_source;
pub mod config;
pub mod coordinated;
pub mod copy;
pub(crate) mod direct_download;
mod direct_link_secret;
pub mod hoster_ban;
pub mod local_remote;
pub mod local_upload;
pub mod magnet_cache;
mod nzb_repair;
pub mod nzb_source;
pub mod onefichier;
pub mod power;
mod repair_dir;
pub mod replica;
pub mod requests;
pub mod retention;
pub mod runner;
pub mod schedule;
pub mod secrets;
pub mod service;
mod seven_zip;
pub mod staged_copies;
pub mod status;
pub mod stremio;
pub mod telegram;

pub use after::AfterNotice;
pub use config::{
    NetworkSettings, Paths, ProviderProxy, ProxyProvider, UsenetProfile, WorkerConfig,
};
pub use power::{AfterAction, AfterPlan, AfterScope, ScheduledStop, ScheduledStopMode};
pub use reborn_transfer::checkpoint::flush_all as flush_checkpoints;
pub use runner::{ProxyCheck, WorkerContext, WorkerError};
