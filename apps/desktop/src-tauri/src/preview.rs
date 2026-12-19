//! «Subir»: watch an item before uploading it, in VLC when it is installed
//! (it plays every format and seeks in streams), else in another player or
//! the system's default app. Files that are not plain files of this
//! computer are streamed from `127.0.0.1` (see `reborn_renamer::preview`).

use reborn_renamer::RenamerState;
use reborn_renamer::preview::{self, PreviewOpen, PreviewServer};
use reborn_worker::service::{LocalService, Res};
use serde::Serialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

#[derive(Serialize)]
pub struct PreviewReport {
    /// `vlc`, `iina`, `mpv` or `default` (the system's app for the file or
    /// URL: a browser for a stream).
    player: &'static str,
    /// The stream's URL, to open it in another player (absent for a file).
    url: Option<String>,
}

#[tauri::command]
pub async fn up_preview(
    handle: AppHandle,
    app: State<'_, Arc<LocalService>>,
    st: State<'_, RenamerState>,
    server: State<'_, PreviewServer>,
    id: u32,
) -> Res<PreviewReport> {
    let open = preview::prepare(&app, &st, &server.streams, id, true).await?;
    let (target, url) = match open {
        PreviewOpen::File { path } => (path.into_os_string(), None),
        PreviewOpen::Stream { path, .. } => {
            let url = format!("{}{path}", server.base_url().await?);
            (url.clone().into(), Some(url))
        }
    };
    play(&handle, target, url)
}

/// «Catálogo»: watches a version of the catalogue, read from its NZB with
/// the download account and streamed from `127.0.0.1`.
#[tauri::command]
pub async fn catalog_preview(
    handle: AppHandle,
    app: State<'_, Arc<LocalService>>,
    server: State<'_, PreviewServer>,
    preview: String,
) -> Res<PreviewReport> {
    let (source, size, name) = app.open_catalog_preview(&preview).await?;
    let path = server.streams.add(source, size, &name);
    let url = format!("{}{path}", server.base_url().await?);
    play(&handle, url.clone().into(), Some(url))
}

/// Opens `target` (a file, or the stream at `url`) in a player.
fn play(handle: &AppHandle, target: std::ffi::OsString, url: Option<String>) -> Res<PreviewReport> {
    if let Some((player, program)) = find_player() {
        if launch(&program, &target).is_ok() {
            return Ok(PreviewReport { player, url });
        }
        tracing::warn!(player, "could not start the player, using the default app");
    }
    let target = target.to_string_lossy().into_owned();
    let opened = if url.is_some() {
        handle.opener().open_url(target, None::<&str>)
    } else {
        handle.opener().open_path(target, None::<&str>)
    };
    opened.map_err(|e| format!("preview_open_failed: {e}"))?;
    Ok(PreviewReport {
        player: "default",
        url,
    })
}

/// A player that opens files and URLs and seeks in streams.
fn find_player() -> Option<(&'static str, PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for (name, bundle) in [("vlc", "VLC.app"), ("iina", "IINA.app")] {
            let mut places = vec![Path::new("/Applications").join(bundle)];
            if let Some(home) = &home {
                places.push(home.join("Applications").join(bundle));
            }
            if let Some(app) = places.into_iter().find(|p| p.is_dir()) {
                return Some((name, app));
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(dir) = std::env::var_os(var) {
                let exe = Path::new(&dir).join(r"VideoLAN\VLC\vlc.exe");
                if exe.is_file() {
                    return Some(("vlc", exe));
                }
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        [("vlc", "vlc"), ("mpv", "mpv")]
            .into_iter()
            .find_map(|(name, bin)| in_path(bin).map(|p| (name, p)))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn in_path(bin: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(bin))
        .find(|p| p.is_file())
}

/// Starts `program` (an app bundle on macOS) with `target`, without
/// waiting for it.
fn launch(program: &Path, target: &OsStr) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        // also hands the file or URL to an app that is already open
        let mut c = Command::new("/usr/bin/open");
        c.arg("-a").arg(program).arg(target);
        c
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let mut c = Command::new(program);
        c.arg(target);
        c
    };
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    // reaped when it ends, so it leaves no zombie behind
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
