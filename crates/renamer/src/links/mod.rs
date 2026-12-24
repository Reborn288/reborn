//! «Buscar enlaces»: finds the versions of a film or an episode in public
//! torrent addons and in the user's saved addons, says which AllDebrid already
//! has, and adds the chosen ones to «Subir». Nothing starts uploading here.
//!
//! Every source is somebody else's and may change, be slow or disappear. Each
//! one is asked on its own, with a time limit: what fails is named, and the
//! rest are shown. Nothing here is used by the jobs of the coordinator.
//!
//! The addresses of the sources stay in this module: the interface gets what
//! is needed to choose, and a number to refer to each one.

pub mod nebula;
mod numbers;
mod pace;
pub mod parse;
mod sending;
mod titles;

pub use sending::{Direct, SendReport, direct, magnets, send};
pub use titles::{Episode, Season, Title, TitleSheet, is_imdb, poster, search, title};

use crate::addons::AddonState;
use crate::providers::MediaKind;
use crate::service::RenamerState;
use crate::session::ScanMode;
use crate::upload;
use futures::StreamExt;
use nebula::Nebula;
use pace::{End, Pace};
use reborn_core::Secret;
use reborn_worker::local_remote::{RemoteListing, RemoteOrigin};
use reborn_worker::requests::SeasonEpisodes;
use reborn_worker::service::{LocalService, Res};
use reborn_worker::stremio::{Addon, AddonError, Kind, StreamSource};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use titles::{kind_name, lenient, media_kind};

const JSON_LIMIT: usize = 8 * 1024 * 1024;
const MAX_TITLES: usize = 24;
/// Versions remembered at once (a long season is about 24 × 100).
const MAX_VERSIONS: usize = 40_000;
/// Versions sent to «Subir» in one go.
const MAX_SEND: usize = 60;
/// Torrents checked in one go.
const MAX_CHECK: usize = 200;
/// How long «AllDebrid does not have it» is believed.
const MISS_TTL: Duration = Duration::from_secs(10 * 60);
/// How long the optional details in Spanish may hold back a title.
const DETAILS_LIMIT: Duration = Duration::from_secs(6);
/// The same for the numbers of every season.
const NUMBERS_LIMIT: Duration = Duration::from_secs(15);
/// How long a search may wait for the first copy of the Nebula catalog. It
/// goes on downloading meanwhile, for the next one.
const NEBULA_LIMIT: Duration = Duration::from_secs(10);
/// How long a saved addon may take, connecting included.
const ADDON_LIMIT: Duration = Duration::from_secs(20);
/// Saved addons asked at once.
const ADDONS_AT_ONCE: usize = 4;
/// Smaller than this, what an addon plays is a notice («downloading…», «not
/// available») in place of the video.
const NOTICE: u64 = 10 << 20;
/// Episodes of TMDB that one episode may be.
const MAX_SAME: usize = 12;

/// The public services used (tests point them at local doubles).
#[derive(Clone)]
pub struct Endpoints {
    pub cinemeta: String,
    pub posters: String,
    pub torrentio: String,
    pub peerflix: String,
    pub nebula: nebula::Endpoints,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            cinemeta: "https://v3-cinemeta.strem.io".into(),
            posters: "https://images.metahub.space/poster/small".into(),
            torrentio: "https://torrentio.strem.fun".into(),
            peerflix: "https://addon.peerflix.mov".into(),
            nebula: nebula::Endpoints::default(),
        }
    }
}

#[derive(Clone)]
enum Source {
    Torrent {
        hash: String,
    },
    Addon(StreamSource),
    /// A reference of Nebula's catalog; see [`nebula_resolved`].
    Nebula {
        id: String,
        previous: Option<String>,
    },
}

/// A version the interface may refer to.
#[derive(Clone)]
struct Known {
    source: Source,
    filename: Option<String>,
    episode: Option<(u32, u32)>,
    /// What `episode` is on TMDB. Empty when it is not known.
    tmdb: Vec<(u32, u32)>,
    /// What its addon says about playing it at once.
    ready: Option<bool>,
    castilian: bool,
}

impl Known {
    /// Whether a file of the torrent is the one this version is about.
    fn wants(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        if let Some(wanted) = &self.filename {
            let wanted = wanted.rsplit(['/', '\\']).next().unwrap_or(wanted);
            let wanted = wanted.to_lowercase();
            let stem = wanted.rsplit_once('.').map_or(&*wanted, |(stem, _)| stem);
            // the video and the subtitles named after it
            return name == wanted
                || name
                    .strip_prefix(stem)
                    .is_some_and(|rest| rest.starts_with('.'));
        }
        self.episode
            .is_none_or(|(s, e)| parse::is_episode(&name, s, e))
    }
}

#[derive(Default)]
struct Memory {
    versions: BTreeMap<u32, Known>,
    next: u32,
    cached: HashMap<String, (bool, Instant)>,
    addons: HashMap<String, Arc<Addon>>,
    /// The addresses given for each Nebula reference, the one to try first.
    resolved: HashMap<String, Vec<String>>,
}

pub struct LinksState {
    endpoints: Endpoints,
    memory: Mutex<Memory>,
    nebula: Arc<Nebula>,
    /// How each public service is treated: never in a hurry, and left alone
    /// once it fails.
    pace: Pace,
}

impl Default for LinksState {
    fn default() -> Self {
        Self::new(Endpoints::default())
    }
}

impl LinksState {
    pub fn new(endpoints: Endpoints) -> Self {
        Self {
            nebula: Arc::new(Nebula::new(endpoints.nebula.clone())),
            endpoints,
            memory: Mutex::default(),
            pace: Pace::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn known(&self, id: u32) -> Res<Known> {
        self.lock()
            .versions
            .get(&id)
            .cloned()
            .ok_or_else(|| "links_version_gone".to_owned())
    }
}

// ───────────── versions ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Torrentio,
    Peerflix,
    /// The addons saved in «Subir → Addons».
    Addons,
    /// The public catalog of 1fichier links.
    Nebula,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionsQuery {
    pub id: String,
    pub kind: Kind,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode: Option<u32>,
    #[serde(default)]
    pub tmdb_id: Option<u64>,
    /// What the episode is on TMDB; empty: the same numbers.
    #[serde(default)]
    pub tmdb: Vec<(u32, u32)>,
    /// Without looking for Spanish first.
    #[serde(default)]
    pub any_language: bool,
    pub providers: Vec<Provider>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Version {
    pub id: u32,
    /// Where it was found: `Torrentio`, `Peerflix` or the addon's name.
    pub found_in: Vec<String>,
    pub release: String,
    /// The file inside the torrent, when it says more than `release`.
    pub file: Option<String>,
    pub quality: String,
    /// Lines of the picture, 0 when unknown.
    pub resolution: u32,
    pub audio: Vec<&'static str>,
    pub size: Option<u64>,
    pub seeders: u32,
    pub torrent: bool,
    /// Whether AllDebrid (or the addon's own service) already has it.
    pub cached: Option<bool>,
    /// The Nebula reference the interface has to ask for before using it.
    pub nebula: Option<String>,
    /// More about the file: the title it was filed under, its length…
    pub details: Option<String>,
    /// The languages are what its uploader said, not read from the file.
    pub declared: bool,
    /// `other_title` and `odd_length`: it may not be what it says.
    pub warnings: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Versions {
    pub versions: Vec<Version>,
    /// Sources that did not answer.
    pub failed: Vec<String>,
}

#[derive(Deserialize)]
struct Streams {
    #[serde(default, deserialize_with = "lenient")]
    streams: Vec<RawStream>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStream {
    info_hash: Option<String>,
    file_idx: Option<i64>,
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    behavior_hints: Option<Hints>,
}

#[derive(Deserialize)]
struct Hints {
    filename: Option<String>,
}

struct Found {
    known: Known,
    version: Version,
    file_idx: Option<i64>,
}

fn from_torrent(raw: RawStream, from: &str, episode: Option<(u32, u32)>) -> Option<Found> {
    let hash = raw.info_hash?.to_ascii_lowercase();
    if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let text = raw.title.or(raw.description).unwrap_or_default();
    let filename = raw
        .behavior_hints
        .and_then(|h| h.filename)
        .or_else(|| parse::video_line(&text));
    if episode.is_some() && raw.file_idx.is_none() && filename.is_none() {
        return None; // nothing says which episode it is
    }
    let all = format!("{} {text}", raw.name.unwrap_or_default());
    let quality = parse::quality(&all);
    let audio = parse::audio(&all);
    Some(Found {
        version: Version {
            id: 0,
            found_in: vec![from.to_owned()],
            release: text.lines().next().unwrap_or_default().to_owned(),
            file: filename.clone(),
            resolution: parse::resolution(&quality),
            quality,
            size: parse::size(&all),
            seeders: parse::seeders(&all),
            torrent: true,
            cached: None,
            audio: audio.clone(),
            nebula: None,
            details: None,
            declared: false,
            warnings: Vec::new(),
        },
        known: Known {
            source: Source::Torrent { hash },
            filename,
            episode,
            tmdb: Vec::new(),
            ready: None,
            castilian: audio.contains(&"cast"),
        },
        file_idx: raw.file_idx,
    })
}

/// Whether an addon says that a source plays at once: `None` when it does not
/// say. What is not ready gives a notice in place of the video, so it is never
/// taken for granted.
fn addon_ready(source: &StreamSource, text: &str) -> Option<bool> {
    let has = |re: &'static str| crate::cached_regex(re).is_match(text);
    if has(r"[⏳⛔⬇]|(?i:\[[a-z]{2,3} download\]|\buncached\b)") {
        return Some(false);
    }
    // the usual marks, and `[AD+]` of Torrentio and its relatives
    if has(r"⚡|\[[A-Z]{2,3}\+\]") {
        return Some(true);
    }
    let url = url::Url::parse(source.url.expose()).ok()?;
    match url.host_str()? {
        "pelis-addon.com" => Some(false),
        // Reborn's own addons only have what AllDebrid opens at once
        "stremio.reborn.dns.army" | "stremio.nebula.dns.army" => Some(true),
        _ => None,
    }
}

/// What follows the page drawn before the file name, up to the next drawing.
fn after_page(text: &str) -> Option<String> {
    let drawing = |c: char| matches!(c, '\u{2600}'..='\u{27bf}' | '\u{1f300}'..='\u{1faff}');
    let name = text.split_once('📄')?.1.split(drawing).next()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn from_addon(source: StreamSource, from: &str, episode: Option<(u32, u32)>) -> Found {
    let name = source.name.clone().unwrap_or_default();
    let text = source.description.clone().unwrap_or_default();
    let all = format!(
        "{name} {text} {}",
        source.filename.as_deref().unwrap_or_default()
    );
    let quality = parse::quality(&all);
    let audio = parse::audio(&all);
    let ready = addon_ready(&source, &format!("{name} {text}"));
    Found {
        version: Version {
            id: 0,
            found_in: vec![from.to_owned()],
            release: source
                .filename
                .clone()
                .or_else(|| after_page(&text))
                .or(Some(text).filter(|t| !t.is_empty()))
                .unwrap_or_else(|| name.clone()),
            file: None,
            resolution: parse::resolution(&quality),
            quality,
            size: parse::size(&all),
            seeders: 0,
            torrent: false,
            cached: ready,
            audio: audio.clone(),
            nebula: None,
            details: None,
            declared: false,
            warnings: Vec::new(),
        },
        known: Known {
            filename: source.filename.clone(),
            source: Source::Addon(source),
            episode,
            tmdb: Vec::new(),
            ready,
            castilian: audio.contains(&"cast"),
        },
        file_idx: None,
    }
}

fn from_nebula(link: nebula::Link) -> Found {
    let warnings = [
        (link.other_title, "other_title"),
        (link.odd_length, "odd_length"),
    ];
    let name = link.filename.clone();
    Found {
        version: Version {
            id: 0,
            found_in: vec!["Nebula".into()],
            release: name.unwrap_or_else(|| link.details.clone()),
            file: None,
            resolution: parse::resolution(&link.quality),
            quality: link.quality,
            size: link.size,
            seeders: 0,
            torrent: false,
            cached: Some(true),
            nebula: Some(link.id.clone()),
            details: Some(link.details).filter(|d| !d.is_empty()),
            declared: !link.measured,
            warnings: warnings
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect(),
            audio: link.audio.clone(),
        },
        known: Known {
            source: Source::Nebula {
                id: link.id,
                previous: link.previous,
            },
            filename: link.filename,
            episode: link.episode,
            tmdb: link.episode.into_iter().collect(),
            ready: Some(true),
            castilian: link.audio.contains(&"cast"),
        },
        file_idx: None,
    }
}

/// Spain's Spanish first, then any Spanish; then the best picture, what is
/// ready to download and what more people share.
fn rank(v: &Version, any_language: bool) -> impl Ord + use<> {
    let audio = if any_language {
        0
    } else if v.audio.contains(&"cast") {
        2
    } else if v.audio.contains(&"esp") {
        1
    } else {
        0
    };
    std::cmp::Reverse((audio, v.resolution, v.cached == Some(true), v.seeders))
}

/// The versions of a film or an episode, the best first.
pub async fn versions(
    app: &LocalService,
    addons: &AddonState,
    st: &LinksState,
    query: VersionsQuery,
) -> Res<Versions> {
    let number = query.id.strip_prefix("tmdb:").map(str::parse::<u64>);
    let tmdb_id = match number {
        Some(id) => Some(id.map_err(|_| "links_query_invalid")?),
        None if is_imdb(&query.id) => query.tmdb_id,
        None => return Err("links_query_invalid".into()),
    };
    let imdb = Some(query.id.clone()).filter(|id| is_imdb(id));
    let episode = match (query.kind, query.season, query.episode) {
        (Kind::Movie, _, _) => None,
        (Kind::Series, Some(s), Some(e)) => Some((s, e)),
        _ => return Err("links_query_invalid".into()),
    };
    let video = match episode {
        Some((s, e)) => format!("{}:{s}:{e}", query.id),
        None => query.id.clone(),
    };
    let path = format!("stream/{}/{video}.json", kind_name(query.kind));
    // the torrent services only know IMDb's ids
    let wants = |p| {
        query.providers.contains(&p)
            && (imdb.is_some() || matches!(p, Provider::Addons | Provider::Nebula))
    };
    let torrents = |wanted: bool, name: &'static str, base: String, only_spanish: bool| {
        let url = format!("{base}/{path}");
        async move {
            if !wanted {
                return Ok((Vec::new(), Vec::new()));
            }
            if !st.pace.turn(name).await {
                return Ok((Vec::new(), vec![format!("{name}:resting")]));
            }
            let asked = app.stremio_client().await?;
            let reply = asked.json::<Streams>(&url, JSON_LIMIT).await;
            st.pace.ended(name, end_of(&reply));
            match reply {
                // made with a debrid account it gives no torrents
                Ok(reply)
                    if !reply.streams.is_empty()
                        && reply.streams.iter().all(|s| s.info_hash.is_none()) =>
                {
                    Ok((Vec::new(), vec![format!("{name}:no_magnets")]))
                }
                Ok(reply) => {
                    // without a single flag it no longer marks them so
                    let marked = reply.streams.iter().any(|s| s.has_flags());
                    let keep = |s: &RawStream| !(only_spanish && marked) || s.in_spanish();
                    let found = reply.streams.into_iter().filter(keep);
                    Ok::<_, String>((
                        found
                            .filter_map(|s| from_torrent(s, name, episode))
                            .collect::<Vec<_>>(),
                        Vec::new(),
                    ))
                }
                Err(_) => Ok((Vec::new(), vec![name.to_owned()])),
            }
        }
    };
    let peerflix = async {
        let wanted = wants(Provider::Peerflix);
        let own = if wanted {
            own_peerflix(app, addons).await
        } else {
            None
        };
        // whoever has its own configuration chose the languages there
        let only_spanish = own.is_none() && !query.any_language;
        let base = own.unwrap_or_else(|| st.endpoints.peerflix.clone());
        torrents(wanted, "Peerflix", base, only_spanish).await
    };
    let own = async {
        if !wants(Provider::Addons) {
            return Ok((Vec::new(), Vec::new()));
        }
        from_saved_addons(app, addons, st, query.kind, &video, episode).await
    };
    let catalog = async {
        let Some(tmdb_id) = tmdb_id.filter(|_| wants(Provider::Nebula)) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let episodes = episode.map(|e| match query.tmdb.len() {
            0 => vec![e],
            n => query.tmdb[..n.min(MAX_SAME)].to_vec(),
        });
        Ok(from_catalog(app, st, tmdb_id, episodes, imdb.clone()).await)
    };
    let (torrentio, peerflix, own, catalog) = tokio::try_join!(
        torrents(
            wants(Provider::Torrentio),
            "Torrentio",
            if query.any_language {
                st.endpoints.torrentio.clone()
            } else {
                format!("{}/language=spanish", st.endpoints.torrentio)
            },
            false,
        ),
        peerflix,
        own,
        catalog,
    )?;
    let mut failed = Vec::new();
    let mut merged: Vec<Found> = Vec::new();
    for (found, bad) in [torrentio, peerflix, own, catalog] {
        failed.extend(bad);
        for f in found {
            let same = |m: &&mut Found| match (&m.known.source, &f.known.source) {
                (Source::Torrent { hash: a }, Source::Torrent { hash: b }) => {
                    a == b
                        && (m.file_idx.is_some() && m.file_idx == f.file_idx
                            || m.known.filename == f.known.filename)
                }
                (Source::Addon(a), Source::Addon(b)) => a.url.expose() == b.url.expose(),
                _ => false,
            };
            if let Some(old) = merged.iter_mut().find(same) {
                for name in f.version.found_in {
                    if !old.version.found_in.contains(&name) {
                        old.version.found_in.push(name);
                    }
                }
                old.version.seeders = old.version.seeders.max(f.version.seeders);
                if old.version.audio.is_empty() {
                    old.version.audio = f.version.audio;
                    old.known.castilian = f.known.castilian;
                }
                if old.known.filename.is_none() {
                    old.known.filename = f.known.filename;
                }
            } else {
                merged.push(f);
            }
        }
    }
    if let Some((season, number)) = episode {
        only_this_episode(&mut merged, season, number);
    }
    let tmdb: Vec<_> = query.tmdb.iter().copied().take(MAX_SAME).collect();
    let mut memory = st.lock();
    let mut versions: Vec<Version> = merged
        .into_iter()
        .map(|f| {
            let (mut version, mut known) = (f.version, f.known);
            match &known.source {
                Source::Torrent { hash } => {
                    version.cached = memory.cached(hash);
                    known.tmdb = tmdb.clone();
                }
                Source::Addon(_) => known.tmdb = tmdb.clone(),
                Source::Nebula { .. } => {}
            }
            version.id = memory.next;
            memory.next = memory.next.wrapping_add(1);
            memory.versions.insert(version.id, known);
            version
        })
        .collect();
    while memory.versions.len() > MAX_VERSIONS {
        memory.versions.pop_first();
    }
    drop(memory);
    versions.sort_by_cached_key(|v| rank(v, query.any_language));
    Ok(Versions { versions, failed })
}

/// The services answer with every file of a pack. When one of them is clearly
/// the episode asked for, the rest of that torrent is left out.
fn only_this_episode(found: &mut Vec<Found>, season: u32, episode: u32) {
    let hash = |f: &Found| match &f.known.source {
        Source::Torrent { hash } => Some(hash.clone()),
        Source::Addon(_) | Source::Nebula { .. } => None,
    };
    let is = |f: &Found| {
        let name = f.known.filename.as_deref();
        name.is_some_and(|n| parse::may_be_episode(n, season, episode))
    };
    let packs: std::collections::HashSet<_> =
        found.iter().filter(|f| is(f)).filter_map(hash).collect();
    found.retain(|f| is(f) || hash(f).is_none_or(|h| !packs.contains(&h)));
}

impl Memory {
    fn cached(&self, hash: &str) -> Option<bool> {
        self.cached
            .get(hash)
            .filter(|(ready, at)| *ready || at.elapsed() < MISS_TTL)
            .map(|(ready, _)| *ready)
    }
}

/// The first time it waits for the catalog; later it is brought up to date
/// meanwhile, and this search uses the copy there is.
async fn from_catalog(
    app: &LocalService,
    st: &LinksState,
    tmdb: u64,
    episodes: Option<Vec<(u32, u32)>>,
    imdb: Option<String>,
) -> (Vec<Found>, Vec<String>) {
    let data = app.data_dir();
    let nothing = |why: &str| (Vec::new(), vec![format!("Nebula{why}")]);
    if st.nebula.stale(data) || st.nebula.status(data).updating {
        let updating = nebula_updating(app, st, false).await;
        if !st.nebula.status(data).ready
            && let Ok(updating) = updating
        {
            // counted from its beginning: only the first question waits
            let limit = NEBULA_LIMIT.saturating_sub(st.nebula.busy_for());
            let _ = tokio::time::timeout(limit, updating).await;
        }
    }
    let status = st.nebula.status(data);
    if !status.ready {
        return nothing(if status.updating { ":updating" } else { "" });
    }
    match st.nebula.links(data, tmdb, episodes, imdb).await {
        Ok(links) => (links.into_iter().map(from_nebula).collect(), Vec::new()),
        Err(error) => {
            tracing::warn!(%error, "the Nebula catalog could not be read");
            nothing("")
        }
    }
}

/// Goes on even if who asked for it leaves.
async fn nebula_updating(
    app: &LocalService,
    st: &LinksState,
    force: bool,
) -> Res<tokio::task::JoinHandle<Res<()>>> {
    let http = app.public_http().await?;
    let (nebula, data) = (Arc::clone(&st.nebula), app.data_dir().to_path_buf());
    Ok(tokio::spawn(async move {
        nebula.update(&http, &data, force).await
    }))
}

pub fn nebula_status(app: &LocalService, st: &LinksState) -> nebula::Status {
    st.nebula.status(app.data_dir())
}

/// Starts looking for a newer catalog now; [`nebula_status`] tells how it goes.
pub async fn nebula_update(app: &LocalService, st: &LinksState) -> Res<nebula::Status> {
    let mut status = nebula_status(app, st);
    if !status.updating {
        drop(nebula_updating(app, st, true).await?);
        status.updating = true;
        status.error = None;
    }
    Ok(status)
}

/// The addresses the interface was given for a Nebula reference. Only
/// 1fichier's are taken.
pub fn nebula_resolved(
    st: &LinksState,
    reference: String,
    url: &str,
    previous: Option<String>,
) -> Res<()> {
    if !nebula::is_reference(&reference) {
        return Err("links_query_invalid".into());
    }
    let mut links = vec![nebula::hoster_link(url).ok_or("links_nebula_answer")?];
    links.extend(previous.as_deref().and_then(nebula::hoster_link));
    let mut memory = st.lock();
    if memory.resolved.len() >= MAX_VERSIONS {
        memory.resolved.clear();
    }
    memory.resolved.insert(reference, links);
    Ok(())
}

/// The address of a Peerflix configuration, from that of its manifest.
fn peerflix_base(manifest: &Secret) -> Option<String> {
    let base = manifest.expose().strip_suffix("/manifest.json")?;
    let url = url::Url::parse(base).ok()?;
    (url.host_str() == Some("addon.peerflix.mov")).then(|| base.to_owned())
}

/// The Peerflix manifest saved by the user, used in place of the plain one.
async fn own_peerflix(app: &LocalService, addons: &AddonState) -> Option<String> {
    for saved in crate::addons::list(app, addons).await.ok()? {
        if let Ok(url) = crate::addons::manifest_url(app, addons, saved.id).await
            && let Some(base) = peerflix_base(&url)
        {
            return Some(base);
        }
    }
    None
}

/// Peerflix marks each language with its flag.
impl RawStream {
    fn text(&self) -> &str {
        let text = self.title.as_deref().or(self.description.as_deref());
        text.unwrap_or_default()
    }

    fn in_spanish(&self) -> bool {
        self.text().contains("🇪🇸")
    }

    fn has_flags(&self) -> bool {
        self.text()
            .contains(|c| matches!(c, '\u{1f1e6}'..='\u{1f1ff}'))
    }
}

fn end_of<T>(reply: &Result<T, AddonError>) -> End {
    match reply {
        Ok(_) => End::Fine,
        Err(AddonError::Refused) => End::Refused,
        Err(_) => End::Failed,
    }
}

/// All of them at once: a slow one does not hold back the others.
async fn from_saved_addons(
    app: &LocalService,
    addons: &AddonState,
    st: &LinksState,
    kind: Kind,
    video: &str,
    episode: Option<(u32, u32)>,
) -> Res<(Vec<Found>, Vec<String>)> {
    let Ok(all) = crate::addons::list(app, addons).await else {
        return Ok((Vec::new(), vec!["Addons".into()]));
    };
    let client = &app.stremio_client().await?;
    let mut answers = futures::stream::iter(all)
        .map(|saved| async move {
            let key = format!("addon:{}", saved.id);
            if st.pace.resting(&key) {
                return Err(format!("{}:resting", saved.name));
            }
            let asked = from_saved_addon(app, addons, st, client, &saved.id, kind, video);
            let answer = tokio::time::timeout(ADDON_LIMIT, asked).await;
            let answer = answer.unwrap_or(Err(AddonError::Unavailable));
            // an addon for films only has nothing to say about a series
            if matches!(answer, Err(AddonError::Selection)) {
                return Ok(Vec::new());
            }
            st.pace.ended(&key, end_of(&answer));
            let Ok(streams) = answer else {
                // connected again the next time: it may have changed
                st.lock().addons.remove(&saved.id);
                return Err(saved.name);
            };
            let found = streams.into_iter();
            Ok(found
                .map(|s| from_addon(s, &saved.name, episode))
                .collect::<Vec<_>>())
        })
        .buffered(ADDONS_AT_ONCE);
    let (mut found, mut failed) = (Vec::new(), Vec::new());
    while let Some(answer) = answers.next().await {
        match answer {
            Ok(streams) => found.extend(streams),
            Err(name) => failed.push(name),
        }
    }
    Ok((found, failed))
}

async fn from_saved_addon(
    app: &LocalService,
    addons: &AddonState,
    st: &LinksState,
    client: &reborn_worker::stremio::Client,
    id: &str,
    kind: Kind,
    video: &str,
) -> Result<Vec<StreamSource>, AddonError> {
    let open = st.lock().addons.get(id).cloned();
    let addon = match open {
        Some(addon) => addon,
        None => {
            let url = crate::addons::manifest_url(app, addons, id.to_owned()).await;
            let url = url.map_err(|_| AddonError::Unavailable)?;
            // it has its own place among the sources
            if peerflix_base(&url).is_some() {
                return Ok(Vec::new());
            }
            let addon = Arc::new(client.connect(url).await?);
            st.lock().addons.insert(id.to_owned(), Arc::clone(&addon));
            addon
        }
    };
    Ok(client.streams(&addon, kind, video).await?.0)
}

/// The errors of AllDebrid that have their own text on screen.
fn plain(error: String) -> String {
    if crate::cached_regex(r"\bMAGNET_TOO_MANY\b").is_match(&error) {
        return "links_magnets_full".into();
    }
    error
}

/// Which of these versions can be downloaded at once. Only asks AllDebrid
/// about the torrents it was not asked about recently.
pub async fn check(app: &LocalService, st: &LinksState, ids: Vec<u32>) -> Res<BTreeMap<u32, bool>> {
    if ids.len() > MAX_CHECK {
        return Err("links_too_many".into());
    }
    let mut hashes = BTreeMap::new();
    let mut result = BTreeMap::new();
    for id in ids {
        let known = st.known(id)?;
        match known.source {
            Source::Torrent { hash } => {
                hashes.insert(id, hash);
            }
            // what an addon does not say stays unknown
            Source::Addon(_) | Source::Nebula { .. } => {
                if let Some(ready) = known.ready {
                    result.insert(id, ready);
                }
            }
        }
    }
    let todo: Vec<String> = {
        let memory = st.lock();
        hashes
            .values()
            .filter(|h| memory.cached(h).is_none())
            .cloned()
            .collect()
    };
    if !todo.is_empty() {
        let found = app.magnets_cached(&todo).await.map_err(plain)?;
        let now = Instant::now();
        let mut memory = st.lock();
        for (hash, ready) in found {
            memory.cached.insert(hash, (ready, now));
        }
    }
    let memory = st.lock();
    for (id, hash) in hashes {
        result.insert(id, memory.cached(&hash).unwrap_or(false));
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
