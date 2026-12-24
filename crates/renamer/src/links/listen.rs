//! Optional listening: says which language is spoken in each audio track, and
//! gives short clips to hear them. The tags of a file are often wrong.
//!
//! It needs `ffmpeg` and Whisper (whisper.cpp) with a voice model: too big to
//! be part of the app, so they are downloaded only when the user asks, from
//! their official releases, and checked against the SHA-256 fixed here. A
//! computer that already has both programs only needs the model.
//!
//! The audio never leaves the computer. The tools read it from Reborn's own
//! server on 127.0.0.1, so AllDebrid only sees Reborn, with its proxy.

use reborn_core::hash::ResumableSha256;
use reborn_media::MediaProbeInfo;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

type Res<T> = Result<T, String>;

const DIR: &str = "listening";
const CLIP_SECS: u64 = 30;
const SAMPLE_SECS: u64 = 25;
/// Where each sample is taken, away from the opening and the credits.
const POINTS: [f64; 3] = [0.15, 0.45, 0.75];
/// Below this Whisper is guessing (music, silence).
const MIN_PROBABILITY: f32 = 0.5;
const MAX_TRACKS: usize = 8;
const TOOL_LIMIT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pack {
    Zip,
    TarGz,
    TarXz,
    /// Not an archive.
    Plain(&'static str),
}

/// Something to download.
#[derive(Debug, Clone)]
struct Part {
    url: String,
    sha256: String,
    size: u64,
    pack: Pack,
    /// What it takes once extracted, more or less.
    disk: u64,
}

const MODEL_FILE: &str = "ggml-small-q5_1.bin";

fn model() -> Part {
    Part {
        url: format!(
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/{MODEL_FILE}"
        ),
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb".into(),
        size: 190_085_487,
        pack: Pack::Plain(MODEL_FILE),
        disk: 190_085_487,
    }
}

/// `ffmpeg` and Whisper for this system; `None` where nobody publishes both.
fn tools(os: &str, arch: &str) -> Option<[Part; 2]> {
    let ffmpeg = |name: &str, sha256: &str, size, pack, disk| Part {
        url: format!(
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n9.1-7-gb19b76de55-{name}"
        ),
        sha256: sha256.into(),
        size,
        pack,
        disk,
    };
    let whisper = |name: &str, sha256: &str, size, pack| Part {
        url: format!("https://github.com/ggml-org/whisper.cpp/releases/download/b5907/{name}"),
        sha256: sha256.into(),
        size,
        pack,
        disk: 15_000_000,
    };
    Some(match (os, arch) {
        ("windows", "x86_64") => [
            ffmpeg(
                "win64-lgpl-shared-9.1.zip",
                "6a8af335105d39a89a4314b03d913e5e2d37a54301ba3c88e9d4a02b04fdced7",
                82_792_900,
                Pack::Zip,
                163_000_000,
            ),
            whisper(
                "whisper-bin-x64.zip",
                "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b",
                9_168_428,
                Pack::Zip,
            ),
        ],
        ("windows", "aarch64") => [
            ffmpeg(
                "winarm64-lgpl-shared-9.1.zip",
                "91171f33f07b04caa67289f8b84f95f67f33ced6a508def30188d635eb081a8e",
                59_335_387,
                Pack::Zip,
                130_000_000,
            ),
            whisper(
                "whisper-bin-win-cpu-arm64.zip",
                "4e522946827dcbc517d3cd7ee8d6cfe760e8143076924ac8513622694aa3ccfd",
                4_379_517,
                Pack::Zip,
            ),
        ],
        ("linux", "x86_64") => [
            ffmpeg(
                "linux64-lgpl-9.1.tar.xz",
                "bf268ec74d429d326b1aabcce78012d463f383ada0a2d1c438f9343a753cb1d6",
                58_722_972,
                Pack::TarXz,
                160_000_000,
            ),
            whisper(
                "whisper-bin-ubuntu-x64.tar.gz",
                "a6199027fe5b4239c84171d2bca4c0ff44ec86a515494d5a39b237b212d429bd",
                10_413_708,
                Pack::TarGz,
            ),
        ],
        ("linux", "aarch64") => [
            ffmpeg(
                "linuxarm64-lgpl-9.1.tar.xz",
                "73e935cda863b75a3b6d7ff9e4ce69c6a07620de345f6bca4d4a1052ae011f34",
                50_407_252,
                Pack::TarXz,
                140_000_000,
            ),
            whisper(
                "whisper-bin-ubuntu-arm64.tar.gz",
                "da2e86ac058e1db0281167355428665b82c0d92e4506d186a3894bec55ceefef",
                4_623_550,
                Pack::TarGz,
            ),
        ],
        _ => return None,
    })
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Whether a file of an archive is needed. Everything is extracted flat, so
/// only its last name counts.
fn needed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == exe("ffmpeg") || lower == exe("whisper-cli") {
        return true;
    }
    let library = lower.ends_with(".dll") || lower.ends_with(".dylib") || lower.contains(".so");
    let stem = lower.trim_start_matches("lib");
    library
        && ["av", "sw", "ggml", "whisper", "gomp"]
            .iter()
            .any(|p| stem.starts_with(p))
}

/// A program of this computer, looked up in `PATH`.
fn installed(name: &str) -> Option<PathBuf> {
    let name = exe(name);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
}

/// The programs to run.
struct Tools {
    ffmpeg: PathBuf,
    whisper: PathBuf,
    model: PathBuf,
}

fn find_tools(data: &Path) -> Option<Tools> {
    let dir = data.join(DIR);
    let model = dir.join(MODEL_FILE);
    if !model.is_file() {
        return None;
    }
    let own = |name: &str| Some(dir.join(exe(name))).filter(|p| p.is_file());
    Some(Tools {
        ffmpeg: own("ffmpeg").or_else(|| installed("ffmpeg"))?,
        whisper: own("whisper-cli").or_else(|| installed("whisper-cli"))?,
        model,
    })
}

/// What has to be downloaded here.
fn parts() -> Option<Vec<Part>> {
    let mut parts = vec![model()];
    if installed("ffmpeg").is_none() || installed("whisper-cli").is_none() {
        parts.extend(tools(std::env::consts::OS, std::env::consts::ARCH)?);
    }
    Some(parts)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// This system needs both programs installed by hand first.
    Unsupported,
    Absent,
    Installing,
    Ready,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    /// To download, in bytes.
    pub download: u64,
    /// On the disk once installed: an estimate, or what it takes now.
    pub disk: u64,
    /// Downloaded so far.
    pub done: u64,
    /// Why the last download failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
struct Progress {
    done: u64,
    running: Option<CancellationToken>,
    error: Option<String>,
}

pub struct Listener {
    progress: Arc<Mutex<Progress>>,
    /// Whisper takes several cores: one version at a time.
    turn: Semaphore,
    clips: Semaphore,
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            progress: Arc::default(),
            turn: Semaphore::new(1),
            clips: Semaphore::new(2),
        }
    }
}

fn lock(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
    progress.lock().unwrap_or_else(|e| e.into_inner())
}

fn size_of(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

impl Listener {
    pub fn status(&self, data: &Path) -> Status {
        let progress = lock(&self.progress);
        let mut status = Status {
            state: State::Absent,
            download: 0,
            disk: 0,
            done: progress.done,
            error: progress.error.clone(),
        };
        if progress.running.is_none() && find_tools(data).is_some() {
            status.state = State::Ready;
            status.disk = size_of(&data.join(DIR));
            return status;
        }
        match parts() {
            None => status.state = State::Unsupported,
            Some(parts) => {
                status.download = parts.iter().map(|p| p.size).sum();
                status.disk = parts.iter().map(|p| p.disk).sum();
            }
        }
        if progress.running.is_some() {
            status.state = State::Installing;
        }
        status
    }

    pub fn ready(&self, data: &Path) -> Res<()> {
        self.tools(data).map(drop)
    }

    fn tools(&self, data: &Path) -> Res<Tools> {
        if lock(&self.progress).running.is_some() {
            return Err("listen_not_installed".into());
        }
        find_tools(data).ok_or_else(|| "listen_not_installed".to_owned())
    }

    /// Starts the download in the background.
    pub fn install(&self, data: &Path, http: reqwest::Client) -> Res<()> {
        let parts = parts().ok_or("listen_unsupported")?;
        self.install_parts(data, http, parts)
    }

    fn install_parts(&self, data: &Path, http: reqwest::Client, parts: Vec<Part>) -> Res<()> {
        let mut state = lock(&self.progress);
        if state.running.is_some() {
            return Ok(());
        }
        let cancel = CancellationToken::new();
        *state = Progress {
            running: Some(cancel.clone()),
            ..Progress::default()
        };
        drop(state);
        let dir = data.join(DIR);
        let progress = Arc::clone(&self.progress);
        tokio::spawn(async move {
            let result = tokio::select! {
                _ = cancel.cancelled() => Err("listen_cancelled".to_owned()),
                r = install_all(&http, &dir, &parts, &progress) => r,
            };
            if result.is_err() {
                // never half installed
                let _ = tokio::fs::remove_dir_all(&dir).await;
            }
            let mut state = lock(&progress);
            state.running = None;
            state.error = result.err().filter(|e| e != "listen_cancelled");
        });
        Ok(())
    }

    /// Stops a download under way, or deletes what was downloaded.
    pub async fn remove(&self, data: &Path) -> Res<()> {
        let running = lock(&self.progress).running.clone();
        if let Some(running) = running {
            running.cancel();
            return Ok(());
        }
        let _turn = self
            .turn
            .acquire()
            .await
            .map_err(|_| "listen_failed".to_owned())?;
        *lock(&self.progress) = Progress::default();
        match tokio::fs::remove_dir_all(data.join(DIR)).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("listen_remove_failed".into()),
        }
    }

    pub async fn languages(&self, data: &Path, url: &str, media: &MediaProbeInfo) -> Res<Heard> {
        let _turn = self
            .turn
            .acquire()
            .await
            .map_err(|_| "listen_failed".to_owned())?;
        let tools = self.tools(data)?;
        let work = tempfile::tempdir().map_err(|_| "listen_failed".to_owned())?;
        let duration = media.duration_secs.unwrap_or(0);
        let points: Vec<u64> = if duration > 120 {
            POINTS
                .iter()
                .map(|p| (duration as f64 * p) as u64)
                .collect()
        } else {
            vec![0]
        };
        let mut tracks = Vec::new();
        for (index, audio) in media.audio.iter().enumerate().take(MAX_TRACKS) {
            let mut heard = Vec::new();
            for from in &points {
                let wav = work.path().join("sample.wav");
                sample(&tools, url, index, *from, &wav).await?;
                heard.extend(detect(&tools, &wav).await?);
            }
            tracks.push(Track::new(index, audio, &heard, points.len()));
        }
        if tracks.is_empty() {
            return Err("links_no_audio".into());
        }
        Ok(Heard { tracks, duration })
    }

    pub async fn clip(
        &self,
        data: &Path,
        url: &str,
        media: &MediaProbeInfo,
        track: usize,
        from: u64,
    ) -> Res<Clip> {
        if track >= media.audio.len() {
            return Err("links_no_audio".into());
        }
        let _turn = self
            .clips
            .acquire()
            .await
            .map_err(|_| "listen_failed".to_owned())?;
        let tools = self.tools(data)?;
        let mp3 = ffmpeg(
            &tools,
            url,
            track,
            from,
            CLIP_SECS,
            &[
                "-ac",
                "2",
                "-ar",
                "44100",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "128k",
                "-f",
                "mp3",
                "-",
            ],
        )
        .await?;
        if mp3.len() < 1000 {
            return Err("listen_nothing_there".into());
        }
        Ok(Clip {
            audio: format!(
                "data:audio/mpeg;base64,{}",
                data_encoding::BASE64.encode(&mp3)
            ),
            tracks: media
                .audio
                .iter()
                .enumerate()
                .map(|(i, a)| Track::new(i, a, &[], 0))
                .collect(),
            duration: media.duration_secs.unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Track {
    /// From 0.
    pub track: usize,
    /// What the file says it is.
    pub tag: String,
    pub codec: String,
    pub channels: i64,
    /// ISO 639-1 code of what is spoken; `None` when it is not clear.
    pub language: Option<String>,
    /// 0 to 1, the average of the samples that agree.
    pub probability: f32,
    /// How many of `samples` agree.
    pub votes: usize,
    pub samples: usize,
}

impl Track {
    fn new(
        track: usize,
        audio: &reborn_media::AudioTrack,
        heard: &[(String, f32)],
        samples: usize,
    ) -> Self {
        let mut votes: BTreeMap<&str, (usize, f32)> = BTreeMap::new();
        for (language, p) in heard.iter().filter(|(_, p)| *p >= MIN_PROBABILITY) {
            let v = votes.entry(language).or_default();
            v.0 += 1;
            v.1 += p;
        }
        let best = votes
            .into_iter()
            .max_by(|(_, a), (_, b)| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        Self {
            track,
            tag: audio.language.clone(),
            codec: audio.codec.clone(),
            channels: audio.channels,
            language: best.map(|(l, _)| l.to_owned()),
            probability: best.map_or(0.0, |(_, (n, p))| p / n as f32),
            votes: best.map_or(0, |(_, (n, _))| n),
            samples,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Heard {
    pub tracks: Vec<Track>,
    pub duration: u64,
}

#[derive(Debug, Serialize)]
pub struct Clip {
    pub audio: String,
    pub tracks: Vec<Track>,
    pub duration: u64,
}

// ───────────── the programs ─────────────

/// The error to show for the last line a tool wrote. Small Linux images may
/// lack `libgomp`, which `whisper-cli` takes from the system.
fn failure(line: &str) -> &'static str {
    if line.contains("error while loading shared libraries") {
        "listen_missing_library"
    } else {
        "listen_failed"
    }
}

async fn run(program: &Path, args: &[&std::ffi::OsStr]) -> Res<std::process::Output> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // its libraries are extracted next to it
    #[cfg(target_os = "linux")]
    if let Some(dir) = program.parent() {
        command.env("LD_LIBRARY_PATH", dir).env_remove("LD_PRELOAD");
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(TOOL_LIMIT, command.output())
        .await
        .map_err(|_| "listen_timeout".to_owned())?
        .map_err(|e| {
            tracing::warn!(error = %e, "a listening tool could not start");
            "listen_failed".to_owned()
        })?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        let last = text.trim().lines().last().unwrap_or_default();
        tracing::warn!(error = %reborn_core::redact(last), "a listening tool failed");
        return Err(failure(last).into());
    }
    Ok(output)
}

async fn ffmpeg(
    tools: &Tools,
    url: &str,
    track: usize,
    from: u64,
    secs: u64,
    output: &[&str],
) -> Res<Vec<u8>> {
    let (from, map, secs) = (from.to_string(), format!("0:a:{track}"), secs.to_string());
    let mut args = vec!["-nostdin", "-v", "error", "-y", "-ss", &from, "-i", url];
    args.extend(["-map", &map, "-t", &secs, "-vn", "-sn", "-dn"]);
    args.extend(["-map_metadata", "-1"]);
    args.extend(output);
    let args: Vec<_> = args.iter().map(std::ffi::OsStr::new).collect();
    Ok(run(&tools.ffmpeg, &args).await?.stdout)
}

/// A sample of a track as Whisper wants it: mono WAV at 16 kHz.
async fn sample(tools: &Tools, url: &str, track: usize, from: u64, wav: &Path) -> Res<()> {
    let out = wav.to_str().ok_or("listen_failed")?;
    let output = ["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", out];
    ffmpeg(tools, url, track, from, SAMPLE_SECS, &output).await?;
    Ok(())
}

async fn detect(tools: &Tools, wav: &Path) -> Res<Option<(String, f32)>> {
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get().div_ceil(2))
        .clamp(1, 4)
        .to_string();
    let arg = |s: &'static str| std::ffi::OsStr::new(s);
    let output = run(
        &tools.whisper,
        &[
            arg("-m"),
            tools.model.as_os_str(),
            arg("-dl"),
            arg("-t"),
            std::ffi::OsStr::new(&threads),
            arg("-f"),
            wav.as_os_str(),
        ],
    )
    .await?;
    Ok(detected(&String::from_utf8_lossy(&output.stderr))
        .or_else(|| detected(&String::from_utf8_lossy(&output.stdout))))
}

/// `auto-detected language: es (p = 0.996691)`
fn detected(text: &str) -> Option<(String, f32)> {
    let c = crate::cached_regex(r"auto-detected language:\s*([a-z]{2,3})\s*\(p\s*=\s*([0-9.]+)\)")
        .captures(text)?;
    Some((c[1].to_owned(), c[2].parse().ok()?))
}

// ───────────── the download ─────────────

async fn install_all(
    http: &reqwest::Client,
    dir: &Path,
    parts: &[Part],
    progress: &Arc<Mutex<Progress>>,
) -> Res<()> {
    let disk = |_: std::io::Error| "listen_disk".to_owned();
    match tokio::fs::remove_dir_all(dir).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(disk(e)),
        _ => {}
    }
    tokio::fs::create_dir_all(dir).await.map_err(disk)?;
    for part in parts {
        let file = dir.join("download.part");
        fetch(http, part, &file, progress).await?;
        let (pack, dir) = (part.pack, dir.to_owned());
        tokio::task::spawn_blocking(move || unpack(pack, &file, &dir))
            .await
            .map_err(|_| "listen_failed".to_owned())?
            .map_err(disk)?;
    }
    if find_tools(dir.parent().unwrap_or(dir)).is_none() {
        return Err("listen_bad_download".into());
    }
    Ok(())
}

async fn fetch(
    http: &reqwest::Client,
    part: &Part,
    file: &Path,
    progress: &Mutex<Progress>,
) -> Res<()> {
    let network = |e: reqwest::Error| {
        tracing::warn!(error = %e.without_url(), "listening download failed");
        "listen_network".to_owned()
    };
    let mut reply = http
        .get(&part.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(network)?;
    let mut out = std::fs::File::create(file).map_err(|_| "listen_disk".to_owned())?;
    let mut hash = ResumableSha256::new();
    let mut size = 0u64;
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(60), reply.chunk())
            .await
            .map_err(|_| "listen_network".to_owned())?
            .map_err(network)?;
        let Some(chunk) = chunk else { break };
        size += chunk.len() as u64;
        if size > part.size {
            return Err("listen_bad_download".into());
        }
        hash.update(&chunk);
        out.write_all(&chunk)
            .map_err(|_| "listen_disk".to_owned())?;
        lock(progress).done += chunk.len() as u64;
    }
    if size != part.size || hash.finalize_hex() != part.sha256 {
        return Err("listen_bad_download".into());
    }
    Ok(())
}

/// Largest file accepted from an archive.
const MAX_MEMBER: u64 = 512 * 1024 * 1024;

fn unpack(pack: Pack, file: &Path, dir: &Path) -> std::io::Result<()> {
    let open = || std::fs::File::open(file).map(std::io::BufReader::new);
    match pack {
        Pack::Plain(name) => return std::fs::rename(file, dir.join(name)),
        Pack::Zip => {
            let mut zip = zip::ZipArchive::new(open()?).map_err(std::io::Error::other)?;
            for i in 0..zip.len() {
                let mut member = zip.by_index(i).map_err(std::io::Error::other)?;
                let name = last_name(&member.name().map_err(std::io::Error::other)?);
                if member.is_file() && needed(&name) {
                    write_member(&mut member, &dir.join(name))?;
                }
            }
        }
        Pack::TarGz => unpack_tar(flate2::read::GzDecoder::new(open()?), dir)?,
        Pack::TarXz => unpack_tar(lzma_rust2::XzReader::new(open()?, true), dir)?,
    }
    std::fs::remove_file(file)
}

fn last_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or_default().into()
}

fn unpack_tar(reader: impl Read, dir: &Path) -> std::io::Result<()> {
    for member in tar::Archive::new(reader).entries()? {
        let mut member = member?;
        let name = last_name(&member.path()?.to_string_lossy());
        if !needed(&name) {
            continue;
        }
        let kind = member.header().entry_type();
        if kind.is_file() {
            write_member(&mut member, &dir.join(name))?;
        } else if kind.is_symlink() {
            // `libwhisper.so.1` → `libwhisper.so.1.9.6`, always in this folder
            #[cfg(unix)]
            if let Some(target) = member.link_name()? {
                let target = last_name(&target.to_string_lossy());
                if needed(&target) {
                    std::os::unix::fs::symlink(target, dir.join(name))?;
                }
            }
        }
    }
    Ok(())
}

fn write_member(member: &mut impl Read, to: &Path) -> std::io::Result<()> {
    let mut out = std::fs::File::create(to)?;
    let copied = std::io::copy(&mut member.take(MAX_MEMBER + 1), &mut out)?;
    if copied > MAX_MEMBER {
        return Err(std::io::Error::other("file too large"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
