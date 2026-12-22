//! «Modo Turbo»: the BBR2 congestion control of Windows 11.
//!
//! It changes a setting of the whole computer, so nothing happens without the
//! user asking for it, Windows asks for administrator permission (UAC) and
//! the state is always read back from Windows rather than remembered.
//! Programs are run by their full path: one of them runs elevated.

// everything but the empty answers is only used on Windows (and by the tests)
#![cfg_attr(not(windows), allow(dead_code))]

use serde::Serialize;

/// First Windows 11 build. Windows 10 has no BBR2.
const WINDOWS_11_BUILD: u32 = 22000;

/// Windows' own code for "the operation was cancelled by the user".
const CANCELLED: i32 = 1223;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct TurboStatus {
    /// Windows 11 or later; the interface hides Turbo otherwise.
    pub available: bool,
    pub enabled: bool,
}

/// The netsh calls that turn Turbo on or off, as one `cmd` line.
fn netsh_chain(enable: bool) -> String {
    let (provider, loopback) = if enable {
        ("bbr2", "disable")
    } else {
        ("cubic", "enable")
    };
    [
        format!("int tcp set supplemental template=Internet congestionprovider={provider}"),
        format!("int tcp set supplemental template=InternetCustom congestionprovider={provider}"),
        format!("int ipv4 set global loopbacklargemtu={loopback}"),
        format!("int ipv6 set global loopbacklargemtu={loopback}"),
    ]
    .map(|args| format!("%SystemRoot%\\System32\\netsh.exe {args}"))
    .join(" && ")
}

/// PowerShell that runs the chain elevated and returns its exit code.
fn elevation_script(enable: bool) -> String {
    format!(
        "try {{ $p = Start-Process -FilePath ($env:SystemRoot + '\\System32\\cmd.exe') \
         -ArgumentList '/d /c {}' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; \
         exit $p.ExitCode }} catch {{ exit {CANCELLED} }}",
        netsh_chain(enable)
    )
}

/// The build number in the output of `reg query … /v CurrentBuildNumber`.
fn parse_build(output: &str) -> Option<u32> {
    output
        .lines()
        .find(|line| line.contains("CurrentBuildNumber"))?
        .split_whitespace()
        .last()?
        .parse()
        .ok()
}

/// `netsh int tcp show supplemental` translates its labels but not the name of
/// the provider.
fn parse_enabled(output: &str) -> bool {
    output.to_ascii_lowercase().contains("bbr2")
}

#[cfg(windows)]
mod system {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Output};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn run(program: &str, args: &[&str]) -> std::io::Result<Output> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Command::new(format!(r"{root}\System32\{program}"))
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }

    pub fn status() -> super::TurboStatus {
        let build = run(
            "reg.exe",
            &[
                "query",
                r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                "/v",
                "CurrentBuildNumber",
            ],
        )
        .ok()
        .and_then(|o| super::parse_build(&String::from_utf8_lossy(&o.stdout)));
        let available = build.is_some_and(|b| b >= super::WINDOWS_11_BUILD);
        let enabled = available
            && run("netsh.exe", &["int", "tcp", "show", "supplemental"])
                .is_ok_and(|o| super::parse_enabled(&String::from_utf8_lossy(&o.stdout)));
        super::TurboStatus { available, enabled }
    }

    pub fn apply(enable: bool) -> std::io::Result<Option<i32>> {
        let script = super::elevation_script(enable);
        run(
            r"WindowsPowerShell\v1.0\powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        )
        .map(|o| o.status.code())
    }
}

#[cfg(not(windows))]
mod system {
    pub fn status() -> super::TurboStatus {
        super::TurboStatus::default()
    }

    pub fn apply(_enable: bool) -> std::io::Result<Option<i32>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

fn set(enable: bool) -> Result<TurboStatus, String> {
    if !system::status().available {
        return Err("turbo_unsupported".into());
    }
    let code = system::apply(enable).map_err(|e| format!("turbo_failed: {e}"))?;
    let now = system::status();
    match code {
        Some(CANCELLED) => Err("turbo_cancelled".into()),
        _ if now.enabled == enable => Ok(now),
        _ => Err("turbo_failed".into()),
    }
}

#[tauri::command]
pub async fn turbo_status() -> Result<TurboStatus, String> {
    tauri::async_runtime::spawn_blocking(system::status)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn turbo_set(enabled: bool) -> Result<TurboStatus, String> {
    tauri::async_runtime::spawn_blocking(move || set(enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_bbr2_on_and_back_to_cubic() {
        let on = netsh_chain(true);
        assert!(on.contains("template=Internet congestionprovider=bbr2"));
        assert!(on.contains("template=InternetCustom congestionprovider=bbr2"));
        assert!(on.contains("ipv4 set global loopbacklargemtu=disable"));
        assert!(on.contains("ipv6 set global loopbacklargemtu=disable"));
        let off = netsh_chain(false);
        assert!(off.contains("congestionprovider=cubic") && !off.contains("bbr2"));
        assert_eq!(off.matches("loopbacklargemtu=enable").count(), 2);
    }

    #[test]
    fn elevation_keeps_the_script_free_of_double_quotes() {
        let script = elevation_script(true);
        assert!(!script.contains('"'), "{script}");
        assert!(script.contains("-FilePath ($env:SystemRoot + '\\System32\\cmd.exe')"));
        assert!(script.contains("-Verb RunAs") && script.contains("exit 1223"));
    }

    #[test]
    fn reads_the_windows_build_and_the_provider() {
        let reg = "\r\nHKEY_LOCAL_MACHINE\\…\r\n    CurrentBuildNumber    REG_SZ    22631\r\n";
        assert_eq!(parse_build(reg), Some(22631));
        assert_eq!(parse_build("ERROR"), None);
        assert!(parse_enabled("Proveedor de control de congestión : bbr2"));
        assert!(!parse_enabled("Congestion Control Provider : cubic"));
    }
}
