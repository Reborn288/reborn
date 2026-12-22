//! Post-upload actions («pause after current» / «power off host»).

use serde::{Deserialize, Serialize};
use std::process::Command;

/// Action to run once the current upload (or upload queue) finishes cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterAction {
    Pause,
    Poweroff,
}

/// Scope for «Subir» local uploads when multiple items are queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterScope {
    Current,
    Queue,
}

/// Scheduled post-upload plan for «Subir».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterPlan {
    pub action: AfterAction,
    pub scope: AfterScope,
}

/// How a time-scheduled pause/poweroff behaves when its target time arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduledStopMode {
    /// Default: at `at`, stop taking new work and wait for the in-flight upload
    /// to finish (fires immediately if idle or already parked/paused).
    FinishCurrent,
    /// Hard cutoff: at `at`, pause/preserve progress and run the action right away.
    Exact,
    /// Graceful window: at `at` behave like `FinishCurrent`, but if an upload is
    /// still running at `deadline_at`, cut cleanly and run the action immediately.
    Window { deadline_at: i64 },
}

/// One-shot time-scheduled pause or host poweroff (in-memory only, never persisted
/// into `config.json` so it never clashes with recurring `SchedulePolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledStop {
    pub action: AfterAction,
    /// Unix timestamp (seconds) when the action begins.
    pub at: i64,
    pub mode: ScheduledStopMode,
}

/// Requests an immediate, clean OS shutdown without requiring root on standard
/// desktop sessions.
pub fn poweroff_host() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if run_cmd("systemctl", &["poweroff"]).is_ok() {
            return Ok(());
        }
        run_cmd("loginctl", &["poweroff"])
    }
    #[cfg(target_os = "macos")]
    {
        run_cmd(
            "osascript",
            &["-e", "tell application \"System Events\" to shut down"],
        )
    }
    #[cfg(target_os = "windows")]
    {
        run_cmd("shutdown", &["/s", "/t", "0"])
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("poweroff is not supported on this platform".into())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        if msg.is_empty() {
            Err(format!("{program} exited with {}", output.status))
        } else {
            Err(format!("{program}: {msg}"))
        }
    }
}
