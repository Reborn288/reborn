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
/// desktop sessions. Programs with unsaved work may still hold it back.
pub fn poweroff_host() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        // Nobody may be there to type a password: fail and say so instead.
        let args = ["poweroff", "--no-ask-password"];
        run_cmd("systemctl", &args)
            .or_else(|first| run_cmd("loginctl", &args).map_err(|e| format!("{first}; {e}")))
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

/// Makes macOS ask now for the permission the power-off needs (Automation →
/// System Events). Nothing to do elsewhere.
pub fn prepare_poweroff() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        run_cmd(
            "osascript",
            &[
                "-e",
                "tell application \"System Events\" to get name of startup disk",
            ],
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args);
    // The AppImage points the loader to its own libraries, which the
    // system's programs must not use.
    #[cfg(target_os = "linux")]
    command
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("LD_PRELOAD");
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|e| format!("{program}: {e}"))?;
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
