//! «Buscar enlaces»: finds the versions of a film or an episode in public
//! torrent addons and in the user's saved addons, says which AllDebrid already
//! has, and adds the chosen ones to «Subir». Nothing starts uploading here.
//!
//! The addresses of the sources stay in this module: the interface gets what
//! is needed to choose, and a number to refer to each one.

pub mod listen;
pub mod nebula;
mod numbers;
pub mod parse;

use crate::addons::AddonState;
use crate::preview::PreviewServer;
use crate::providers::MediaKind;
use crate::service::RenamerState;
use crate::session::ScanMode;
use crate::upload;
use futures::StreamExt;
use listen::Listener;
use nebula::Nebula;
use reborn_core::Secret;
use reborn_media::MediaProbeInfo;
use reborn_worker::local_remote::{RemoteListing, RemoteOrigin};
use reborn_worker::requests::SeasonEpisodes;
use reborn_worker::service::{LocalService, Res};
use reborn_worker::stremio::{Addon, Kind, StreamSource};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
/// How long the first search may wait for the Nebula catalog.
const NEBULA_LIMIT: Duration = Duration::from_secs(150);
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

/// A version opened to be listened to.
#[derive(Clone)]
struct Opened {
    url: String,
    media: MediaProbeInfo,
    at: Instant,
}

#[derive(Default)]
struct Memory {
    versions: BTreeMap<u32, Known>,
    next: u32,
    cached: HashMap<String, (bool, Instant)>,
    addons: HashMap<String, Arc<Addon>>,
    opened: HashMap<u32, Opened>,
    /// The addresses given for each Nebula reference, the one to try first.
    resolved: HashMap<String, Vec<String>>,
}

pub struct LinksState {
    endpoints: Endpoints,
    memory: Mutex<Memory>,
    /// Gives the audio to the listening tools, through Reborn's own reader.
    server: PreviewServer,
    pub listener: Listener,
    nebula: Arc<Nebula>,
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
            server: PreviewServer::default(),
            listener: Listener::default(),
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

// ───────────── titles ─────────────

#[derive(Debug, Serialize, PartialEq)]
pub struct Title {
    /// `tt1234567`, or `tmdb:<id>` until it is opened.
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub year: String,
    /// Only on TMDB; otherwise see [`poster`].
    pub poster: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TitleSheet {
    #[serde(flatten)]
    pub title: Title,
    pub tmdb_id: Option<u64>,
    pub overview: String,
    pub seasons: Vec<Season>,
    /// Some season is numbered in another way on TMDB.
    pub renumbered: bool,
}

#[derive(Debug, Serialize)]
pub struct Season {
    pub season: u32,
    pub episodes: Vec<Episode>,
}

#[derive(Debug, Serialize)]
pub struct Episode {
    pub episode: u32,
    pub name: String,
    /// `yyyy-MM-dd`, empty when unknown.
    pub date: String,
    /// The season and number on TMDB: what requests, Reborn's catalog and
    /// Nebula call it. Empty when it is not known.
    pub tmdb: Vec<(u32, u32)>,
    /// Reborn has all of it.
    pub in_reborn: bool,
}

#[derive(Deserialize)]
struct Metas {
    #[serde(default)]
    metas: Vec<Meta>,
}

#[derive(Deserialize)]
struct MetaReply {
    #[serde(default)]
    meta: Option<Meta>,
}

#[derive(Deserialize)]
struct Meta {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "releaseInfo")]
    release_info: Option<serde_json::Value>,
    #[serde(default)]
    year: Option<serde_json::Value>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    moviedb_id: Option<serde_json::Value>,
    #[serde(default)]
    videos: Vec<Video>,
}

#[derive(Deserialize)]
struct Video {
    season: Option<i64>,
    episode: Option<i64>,
    number: Option<i64>,
    name: Option<String>,
    title: Option<String>,
    released: Option<String>,
}

fn text_of(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

impl Meta {
    fn title(&self, kind: Kind) -> Title {
        let year = text_of(self.release_info.as_ref().or(self.year.as_ref()));
        Title {
            id: self.id.clone(),
            kind,
            name: self.name.clone(),
            year,
            poster: None,
        }
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    }
}

pub fn is_imdb(id: &str) -> bool {
    id.strip_prefix("tt")
        .is_some_and(|n| (5..=12).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

async fn json<T: serde::de::DeserializeOwned>(app: &LocalService, url: &str) -> Res<T> {
    app.stremio_client()
        .await?
        .json(url, JSON_LIMIT)
        .await
        .map_err(|_| "links_unavailable".to_owned())
}

async fn meta(app: &LocalService, st: &LinksState, id: &str, kind: Kind) -> Res<Option<Meta>> {
    let url = format!(
        "{}/meta/{}/{id}.json",
        st.endpoints.cinemeta,
        kind_name(kind)
    );
    let reply: MetaReply = json(app, &url).await?;
    Ok(reply.meta.filter(|m| !m.name.is_empty()))
}

/// Titles that match `query`: a name, an IMDb id, or a TMDB or IMDb address.
pub async fn search(
    app: &LocalService,
    renamer: &RenamerState,
    st: &LinksState,
    query: String,
    kind: Kind,
) -> Res<Vec<Title>> {
    let query = query.trim();
    if query.is_empty() || query.len() > 512 {
        return Err("links_query_invalid".into());
    }
    let tmdb = crate::cached_regex(
        r"(?i)themoviedb\.org/(?:[a-z]{2}(?:-[a-z]{2})?/)?(movie|tv)/(\d{1,12})",
    );
    if let Some(c) = tmdb.captures(query) {
        let kind = if c[1].eq_ignore_ascii_case("tv") {
            Kind::Series
        } else {
            Kind::Movie
        };
        let sheet = title(app, st, format!("tmdb:{}", &c[2]), kind).await?;
        return Ok(vec![sheet.title]);
    }
    if let Some(m) = crate::cached_regex(r"\btt\d{5,12}\b").find(query) {
        // the id does not say what it is, and asked for a film the service
        // may answer with another title: a series with episodes is certain
        let series = meta(app, st, m.as_str(), Kind::Series).await?;
        if let Some(found) = series.filter(|s| !s.videos.is_empty()) {
            return Ok(vec![found.title(Kind::Series)]);
        }
        if let Some(found) = meta(app, st, m.as_str(), Kind::Movie).await? {
            return Ok(vec![found.title(Kind::Movie)]);
        }
        return Ok(Vec::new());
    }
    // with a TMDB key the names are in Spanish
    let found = renamer.search_titles(query, media_kind(kind)).await;
    if !found.is_empty() {
        return Ok(found
            .into_iter()
            .take(MAX_TITLES)
            .map(|c| Title {
                id: format!("tmdb:{}", c.tmdb_id),
                kind,
                name: c.title,
                year: if c.year > 0 {
                    c.year.to_string()
                } else {
                    String::new()
                },
                poster: c.poster,
            })
            .collect());
    }
    let mut url = url::Url::parse(&st.endpoints.cinemeta).map_err(|_| "links_unavailable")?;
    url.path_segments_mut()
        .map_err(|()| "links_unavailable")?
        .extend(["catalog", kind_name(kind), "top"])
        .push(&format!("search={query}.json"));
    let reply: Metas = json(app, url.as_str()).await?;
    Ok(reply
        .metas
        .iter()
        .filter(|m| is_imdb(&m.id) && !m.name.is_empty())
        .take(MAX_TITLES)
        .map(|m| m.title(kind))
        .collect())
}

fn media_kind(kind: Kind) -> MediaKind {
    match kind {
        Kind::Movie => MediaKind::Movie,
        Kind::Series => MediaKind::Tv,
    }
}

/// One title with its seasons. `id` is an IMDb id or `tmdb:<id>`. A title
/// without IMDb id keeps the TMDB one: only addons and Nebula understand it.
pub async fn title(app: &LocalService, st: &LinksState, id: String, kind: Kind) -> Res<TitleSheet> {
    let mut details = None;
    let mut tmdb_id = None;
    let imdb = if let Some(tmdb) = id.strip_prefix("tmdb:") {
        let tmdb: u64 = tmdb.parse().map_err(|_| "links_query_invalid")?;
        let sheet = app
            .requests_title(kind_name(kind), tmdb)
            .await
            .map_err(|_| "links_no_details")?
            .info
            .ok_or("links_no_details")?;
        let imdb = sheet.imdb_id.clone().filter(|i| is_imdb(i));
        tmdb_id = Some(tmdb);
        details = Some(sheet);
        imdb
    } else if is_imdb(&id) {
        Some(id)
    } else {
        return Err("links_query_invalid".into());
    };
    let meta = match &imdb {
        Some(imdb) => match meta(app, st, imdb, kind).await {
            // Cinemeta may not know it, or be down: TMDB's sheet is enough
            Ok(None) | Err(_) if details.is_some() => None,
            Ok(None) => return Err("links_title_unknown".into()),
            other => other?,
        },
        None => None,
    };
    tmdb_id = tmdb_id.or_else(|| {
        let found = meta.as_ref().and_then(|m| m.moviedb_id.as_ref());
        text_of(found).parse().ok()
    });
    if let (None, Some(tmdb)) = (&details, tmdb_id) {
        // optional: without them the title stays as Cinemeta gives it
        let asked = app.requests_title(kind_name(kind), tmdb);
        details = tokio::time::timeout(DETAILS_LIMIT, asked)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|d| d.info);
    }
    let details = details.unwrap_or_default();
    let mut title = match &meta {
        Some(meta) => meta.title(kind),
        None => Title {
            id: String::new(),
            kind,
            name: details.original_title.clone().unwrap_or_default(),
            year: details.year.map(|y| y.to_string()).unwrap_or_default(),
            poster: None,
        },
    };
    title.id = match (imdb, tmdb_id) {
        (Some(imdb), _) => imdb,
        (None, tmdb) => format!("tmdb:{}", tmdb.unwrap_or_default()),
    };
    let given = |text: Option<String>| text.filter(|t| !t.is_empty());
    title.name = given(details.title).unwrap_or(title.name);
    let (described, videos) = meta.map_or_else(Default::default, |m| (m.description, m.videos));
    let overview = given(details.overview).or(described).unwrap_or_default();
    title.poster = details
        .poster
        .filter(|p| p.starts_with("https://image.tmdb.org/"));
    let mut seasons = Vec::new();
    let mut renumbered = false;
    if kind == Kind::Series {
        seasons = seasons_of(videos);
        let numbers: Vec<u32> = details.seasons.iter().map(|s| s.season).collect();
        let tmdb = match tmdb_id {
            Some(tmdb) => episodes_of(app, tmdb, numbers).await,
            None => BTreeMap::new(),
        };
        if seasons.is_empty() {
            seasons = tmdb.iter().map(|(n, list)| Season::of(*n, list)).collect();
        }
        if !tmdb.is_empty() {
            renumbered = numbers::relate(&mut seasons, &tmdb);
        }
        seasons.retain(|s| !s.episodes.is_empty());
        seasons.sort_by_key(|s| (s.season == 0, s.season)); // specials last
    }
    Ok(TitleSheet {
        title,
        tmdb_id,
        overview,
        seasons,
        renumbered,
    })
}

impl Season {
    fn of(season: u32, list: &SeasonEpisodes) -> Self {
        let episodes = list.episodes.iter().map(|e| {
            let episode = Episode {
                episode: e.episode,
                name: e.name.clone().unwrap_or_default(),
                date: e.air_date.clone().unwrap_or_default(),
                tmdb: Vec::new(),
                in_reborn: false,
            };
            (e.episode, episode)
        });
        let episodes: BTreeMap<_, _> = episodes.collect();
        Self {
            season,
            episodes: episodes.into_values().collect(),
        }
    }
}

fn seasons_of(videos: Vec<Video>) -> Vec<Season> {
    let mut seasons: BTreeMap<u32, BTreeMap<u32, Episode>> = BTreeMap::new();
    for video in videos {
        let number = |n: Option<i64>| n.and_then(|n| u32::try_from(n).ok());
        let (Some(season), Some(episode)) =
            (number(video.season), number(video.episode.or(video.number)))
        else {
            continue;
        };
        seasons.entry(season).or_default().insert(
            episode,
            Episode {
                episode,
                name: video.name.or(video.title).unwrap_or_default(),
                date: video
                    .released
                    .and_then(|d| d.get(..10).map(str::to_owned))
                    .unwrap_or_default(),
                tmdb: Vec::new(),
                in_reborn: false,
            },
        );
    }
    seasons
        .into_iter()
        .map(|(season, episodes)| Season {
            season,
            episodes: episodes.into_values().collect(),
        })
        .collect()
}

/// TMDB's episodes of each season, as many as answer in time.
async fn episodes_of(
    app: &LocalService,
    tmdb: u64,
    seasons: Vec<u32>,
) -> BTreeMap<u32, SeasonEpisodes> {
    let mut found = BTreeMap::new();
    let mut asked = futures::stream::iter(seasons)
        .map(|season| async move { (season, app.requests_episodes(tmdb, season).await) })
        .buffer_unordered(8);
    let all = async {
        while let Some((season, list)) = asked.next().await {
            if let Ok(list) = list {
                found.insert(season, list);
            }
        }
    };
    let _ = tokio::time::timeout(NUMBERS_LIMIT, all).await;
    drop(asked);
    found
}

/// The poster of a title as a `data:` address: the interface only loads
/// pictures from TMDB.
pub async fn poster(app: &LocalService, st: &LinksState, id: String) -> Res<Option<String>> {
    if !is_imdb(&id) {
        return Ok(None);
    }
    let url = Secret::new(format!("{}/{id}/img", st.endpoints.posters));
    Ok(app
        .stremio_client()
        .await?
        .poster(&url)
        .await
        .unwrap_or(None))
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
    #[serde(default)]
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
            castilian: audio.contains(&"cast"),
        },
        file_idx: raw.file_idx,
    })
}

/// Whether a source is played through PeLis, which marks with ⚡ what the
/// account already has and answers with a short notice for the rest.
fn is_pelis(source: &StreamSource) -> bool {
    url::Url::parse(source.url.expose()).is_ok_and(|u| u.host_str() == Some("pelis-addon.com"))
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
            // the usual mark of addons for what plays at once
            cached: Some(name.contains('⚡')).filter(|c| *c || is_pelis(&source)),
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
    let torrents =
        |wanted: bool, name: &'static str, base: String, keep: fn(&RawStream) -> bool| {
            let url = format!("{base}/{path}");
            async move {
                if !wanted {
                    return Ok((Vec::new(), Vec::new()));
                }
                match json::<Streams>(app, &url).await {
                    // made with a debrid account it gives no torrents
                    Ok(reply)
                        if !reply.streams.is_empty()
                            && reply.streams.iter().all(|s| s.info_hash.is_none()) =>
                    {
                        Ok((Vec::new(), vec![format!("{name}:no_magnets")]))
                    }
                    Ok(reply) => Ok::<_, String>((
                        reply
                            .streams
                            .into_iter()
                            .filter(keep)
                            .filter_map(|s| from_torrent(s, name, episode))
                            .collect::<Vec<_>>(),
                        Vec::new(),
                    )),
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
        let keep: fn(&RawStream) -> bool = if own.is_some() || query.any_language {
            |_| true
        } else {
            in_spanish
        };
        let base = own.unwrap_or_else(|| st.endpoints.peerflix.clone());
        torrents(wanted, "Peerflix", base, keep).await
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
            |_| true,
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
    let mut memory = st.lock();
    let mut versions: Vec<Version> = merged
        .into_iter()
        .map(|f| {
            let mut version = f.version;
            if let Source::Torrent { hash } = &f.known.source {
                version.cached = memory.cached(hash);
            }
            version.id = memory.next;
            memory.next = memory.next.wrapping_add(1);
            memory.versions.insert(version.id, f.known);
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
    if st.nebula.stale(data) || st.nebula.status(data).updating {
        let updating = nebula_updating(app, st, false).await;
        if !st.nebula.status(data).ready
            && let Ok(updating) = updating
        {
            let _ = tokio::time::timeout(NEBULA_LIMIT, updating).await;
        }
    }
    if !st.nebula.status(data).ready {
        return (Vec::new(), vec!["Nebula".into()]);
    }
    let links = st.nebula.links(data, tmdb, episodes, imdb).await;
    (links.into_iter().map(from_nebula).collect(), Vec::new())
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
fn in_spanish(raw: &RawStream) -> bool {
    let text = raw.title.as_deref().or(raw.description.as_deref());
    text.is_some_and(|t| t.contains("🇪🇸"))
}

async fn from_saved_addons(
    app: &LocalService,
    addons: &AddonState,
    st: &LinksState,
    kind: Kind,
    video: &str,
    episode: Option<(u32, u32)>,
) -> Res<(Vec<Found>, Vec<String>)> {
    let client = app.stremio_client().await?;
    let mut found = Vec::new();
    let mut failed = Vec::new();
    for saved in crate::addons::list(app, addons).await.unwrap_or_default() {
        let open = st.lock().addons.get(&saved.id).cloned();
        let streams = async {
            let addon = match open {
                Some(addon) => addon,
                None => {
                    let url = crate::addons::manifest_url(app, addons, saved.id.clone()).await?;
                    let addon = client.connect(url).await.map_err(|e| e.to_string())?;
                    let addon = Arc::new(addon);
                    st.lock()
                        .addons
                        .insert(saved.id.clone(), Arc::clone(&addon));
                    addon
                }
            };
            // it has its own place among the sources
            if peerflix_base(addon.manifest_url()).is_some() {
                return Ok((Vec::new(), 0));
            }
            client
                .streams(&addon, kind, video)
                .await
                .map_err(|e| e.to_string())
        };
        match streams.await {
            Ok((streams, _)) => found.extend(
                streams
                    .into_iter()
                    .map(|s| from_addon(s, &saved.name, episode)),
            ),
            // an addon for films only has nothing to say about a series
            Err(e) if e == "addon_selection_invalid" => {}
            Err(_) => failed.push(saved.name),
        }
    }
    Ok((found, failed))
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
        match st.known(id)?.source {
            Source::Torrent { hash } => {
                hashes.insert(id, hash);
            }
            Source::Addon(_) | Source::Nebula { .. } => {
                result.insert(id, true);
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
        let found = app.magnets_cached(&todo).await?;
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

// ───────────── «Subir» ─────────────

#[derive(Debug, Default, Serialize)]
pub struct SendReport {
    /// Versions whose files are in the «Subir» list.
    pub sent: Vec<u32>,
    pub failed: Vec<(u32, String)>,
    /// Files added.
    pub added: usize,
    /// Files identified as the title they were searched for.
    pub identified: usize,
    /// Files left out because they are not video: names.
    pub skipped: Vec<String>,
}

/// The file of a Nebula reference, from the first of its addresses that
/// AllDebrid can open. A small file is a notice in place of the video.
async fn nebula_listing(
    app: &LocalService,
    st: &LinksState,
    id: &str,
    previous: Option<&String>,
) -> Res<RemoteListing> {
    let mut links = st.lock().resolved.get(id).cloned().unwrap_or_default();
    if links.is_empty() {
        return Err("links_nebula_unresolved".into());
    }
    links.extend(previous.cloned());
    let mut seen = std::collections::HashSet::new();
    let mut error = "links_file_missing".to_owned();
    for link in links.iter().filter(|l| seen.insert(l.as_str())) {
        match app.list_remote_link(link, None).await {
            Ok(listing) if listing.files.iter().any(|f| f.file.size != nebula::DECOY) => {
                return Ok(listing);
            }
            Ok(_) => error = "links_file_missing".into(),
            Err(e) => error = e,
        }
    }
    Err(error)
}

/// The file of an addon's source. PeLis plays a small notice in place of a
/// video that is not ready.
async fn addon_listing(app: &LocalService, source: &StreamSource) -> Res<RemoteListing> {
    const NOTICE: u64 = 10 << 20;
    let mut listing = app.list_remote_direct(source.url.expose(), None).await?;
    if is_pelis(source) && listing.files.iter().all(|f| f.file.size < NOTICE) {
        return Err("links_addon_notice".into());
    }
    if let Some(filename) = &source.filename {
        listing.apply_addon_filename(filename);
    }
    Ok(listing)
}

async fn torrent_listing(app: &LocalService, hash: &str, wanted: &[Known]) -> Res<RemoteListing> {
    let link = format!("magnet:?xt=urn:btih:{hash}");
    // a film without a file name: whatever video the torrent has
    let any = wanted
        .iter()
        .any(|k| k.filename.is_none() && k.episode.is_none());
    let filter = |name: &str| any || wanted.iter().any(|k| k.wants(name));
    let listing = app.list_remote_link_only(&link, &filter).await?;
    if listing.files.is_empty() {
        return Err("links_file_missing".into());
    }
    Ok(listing)
}

/// Adds the chosen versions to the «Subir» list, without starting them. The
/// episodes chosen from the same pack are added together.
pub async fn send(
    app: &LocalService,
    renamer: &RenamerState,
    st: &LinksState,
    ids: Vec<u32>,
    kind: Kind,
    tmdb_id: Option<u64>,
) -> Res<SendReport> {
    if ids.is_empty() || ids.len() > MAX_SEND {
        return Err("links_too_many".into());
    }
    let mode = match kind {
        Kind::Movie => ScanMode::Movies,
        Kind::Series => ScanMode::Tv,
    };
    let mut report = SendReport::default();
    // files whose name does not say the episode the catalog gives them
    let mut unnumbered: Vec<(u32, (u32, u32))> = Vec::new();
    let mut packs: BTreeMap<String, Vec<(u32, Known)>> = BTreeMap::new();
    let mut added = Vec::new();
    let mut castilian = Vec::new();
    for id in ids {
        let known = st.known(id)?;
        match &known.source {
            Source::Torrent { hash } => {
                packs.entry(hash.clone()).or_default().push((id, known));
            }
            Source::Addon(source) => {
                let result = match addon_listing(app, source).await {
                    Ok(listing) => upload::add_prepared(renamer, listing, mode).await,
                    Err(e) => Err(e),
                };
                match result {
                    Ok(r) if r.added_ids.is_empty() => {
                        report.failed.push((id, "links_nothing_added".into()));
                    }
                    Ok(r) => {
                        if known.castilian {
                            castilian.extend(&r.added_ids);
                        }
                        added.extend(r.added_ids);
                        report.sent.push(id);
                    }
                    Err(e) => report.failed.push((id, e)),
                }
            }
            Source::Nebula {
                id: reference,
                previous,
            } => {
                let result = match nebula_listing(app, st, reference, previous.as_ref()).await {
                    Ok(listing) => {
                        let bare = known.episode.filter(|_| {
                            !listing
                                .files
                                .iter()
                                .any(|f| parse::says_an_episode(&f.file.name))
                        });
                        let added = upload::add_prepared(renamer, listing, mode).await;
                        added.map(|r| (r, bare))
                    }
                    Err(e) => Err(e),
                };
                match result {
                    Ok((r, _)) if r.added_ids.is_empty() => {
                        report.failed.push((id, "links_nothing_added".into()));
                        report.skipped.extend(r.skipped);
                    }
                    Ok((r, bare)) => {
                        if known.castilian {
                            castilian.extend(&r.added_ids);
                        }
                        if let (Some(episode), [one]) = (bare, &r.added_ids[..]) {
                            unnumbered.push((*one, episode));
                        }
                        added.extend(r.added_ids);
                        report.sent.push(id);
                    }
                    Err(e) => report.failed.push((id, e)),
                }
            }
        }
    }
    for (hash, versions) in packs {
        let (ids, known): (Vec<u32>, Vec<Known>) = versions.into_iter().unzip();
        let result = match torrent_listing(app, &hash, &known).await {
            Ok(listing) => upload::add_prepared(renamer, listing, mode).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(r) if r.added_ids.is_empty() => {
                report.skipped.extend(r.skipped);
                let why = |id| (id, "links_nothing_added".to_owned());
                report.failed.extend(ids.into_iter().map(why));
            }
            Ok(r) => {
                if known.iter().all(|k| k.castilian) {
                    castilian.extend(&r.added_ids);
                }
                added.extend(r.added_ids);
                report.sent.extend(ids);
            }
            Err(e) => report
                .failed
                .extend(ids.into_iter().map(|id| (id, e.clone()))),
        }
    }
    report.added = added.len();
    if !castilian.is_empty() {
        // only where the file itself does not say its languages
        let _ = renamer
            .set_upload_languages(castilian, vec!["spa".into()], false)
            .await;
    }
    if let Some(tmdb) = tmdb_id {
        report.identified = renamer.identify_as(&added, media_kind(kind), tmdb).await;
        for (id, (season, episode)) in unnumbered {
            let _ = renamer
                .set_episode(
                    id,
                    season as i32,
                    vec![episode as i32],
                    Some("upload".into()),
                )
                .await;
        }
    }
    Ok(report)
}

// ───────────── addresses ─────────────

#[derive(Debug, Serialize)]
pub struct Direct {
    pub url: String,
    pub name: String,
    pub size: u64,
}

/// The files of a version. A torrent has to be on AllDebrid: this never
/// makes it download one.
async fn listing_of(app: &LocalService, st: &LinksState, id: u32) -> Res<RemoteListing> {
    let known = st.known(id)?;
    match &known.source {
        Source::Torrent { hash } => {
            if check(app, st, vec![id]).await?.get(&id) != Some(&true) {
                return Err("links_not_cached".into());
            }
            torrent_listing(app, hash, std::slice::from_ref(&known)).await
        }
        Source::Addon(source) => addon_listing(app, source).await,
        Source::Nebula { id, previous } => nebula_listing(app, st, id, previous.as_ref()).await,
    }
}

/// The address the video of a version is downloaded from. It is made with
/// the account, and the connection, of this computer.
pub async fn direct(app: &LocalService, st: &LinksState, id: u32) -> Res<Direct> {
    let listing = listing_of(app, st, id).await?;
    let video = listing
        .files
        .iter()
        .max_by_key(|f| f.file.size)
        .ok_or("links_file_missing")?;
    let url = match &listing.origin {
        RemoteOrigin::Direct { .. } => match st.known(id)?.source {
            // its own address may carry the keys of the addon
            Source::Addon(source) => app
                .stremio_client()
                .await?
                .final_address(&source.url)
                .await
                .map_err(|e| e.to_string())?,
            _ => return Err("links_file_missing".into()),
        },
        _ if video.file.archive.is_some() => return Err("links_in_archive".into()),
        _ => {
            let link = video.file.source_file_id.as_deref();
            app.alldebrid_url(link.ok_or("links_file_missing")?).await?
        }
    };
    Ok(Direct {
        url,
        name: video.file.name.clone(),
        size: video.file.size,
    })
}

/// The magnets of these versions; those that are not torrents have none.
pub fn magnets(st: &LinksState, ids: Vec<u32>) -> Res<BTreeMap<u32, String>> {
    if ids.len() > MAX_VERSIONS {
        return Err("links_too_many".into());
    }
    let mut found = BTreeMap::new();
    for id in ids {
        let known = st.known(id)?;
        if let Source::Torrent { hash } = known.source {
            let mut magnet = format!("magnet:?xt=urn:btih:{hash}");
            if let Some(name) = known.filename {
                let name: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                magnet += &format!("&dn={}", name.replace('+', "%20"));
            }
            found.insert(id, magnet);
        }
    }
    Ok(found)
}

// ───────────── listening ─────────────

/// Opens a version to read its audio. A torrent has to be on AllDebrid: this
/// never makes it download one.
async fn open(app: &LocalService, st: &LinksState, id: u32) -> Res<Opened> {
    const KEEP: Duration = Duration::from_secs(3600);
    let recent = st.lock().opened.get(&id).cloned();
    if let Some(opened) = recent.filter(|o| o.at.elapsed() < KEEP) {
        return Ok(opened);
    }
    let listing = listing_of(app, st, id).await?;
    let video = listing
        .files
        .iter()
        .filter(|f| f.media.is_some())
        .max_by_key(|f| f.file.size)
        .ok_or("links_no_audio")?;
    let source = app.open_preview(&listing.origin, &video.file).await?;
    let path = st
        .server
        .streams
        .add(source, video.file.size, &video.file.name);
    let opened = Opened {
        url: format!("{}{path}", st.server.base_url().await?),
        media: video.media.clone().unwrap_or_default(),
        at: Instant::now(),
    };
    let mut memory = st.lock();
    memory.opened.retain(|_, o| o.at.elapsed() < KEEP);
    memory.opened.insert(id, opened.clone());
    Ok(opened)
}

/// The language spoken in each audio track of a version.
pub async fn listen(app: &LocalService, st: &LinksState, id: u32) -> Res<listen::Heard> {
    st.listener.ready(app.data_dir())?;
    let opened = open(app, st, id).await?;
    st.listener
        .languages(app.data_dir(), &opened.url, &opened.media)
        .await
}

/// Half a minute of an audio track, to hear it: a `data:` address with MP3.
pub async fn clip(
    app: &LocalService,
    st: &LinksState,
    id: u32,
    track: usize,
    from_secs: u64,
) -> Res<listen::Clip> {
    st.listener.ready(app.data_dir())?;
    let opened = open(app, st, id).await?;
    st.listener
        .clip(app.data_dir(), &opened.url, &opened.media, track, from_secs)
        .await
}

pub fn listener_status(app: &LocalService, st: &LinksState) -> listen::Status {
    st.listener.status(app.data_dir())
}

/// Starts downloading what listening needs; [`listener_status`] tells how it goes.
pub async fn listener_install(app: &LocalService, st: &LinksState) -> Res<listen::Status> {
    let http = app.public_http().await?;
    st.listener.install(app.data_dir(), http)?;
    Ok(listener_status(app, st))
}

pub async fn listener_remove(app: &LocalService, st: &LinksState) -> Res<listen::Status> {
    st.listener.remove(app.data_dir()).await?;
    Ok(listener_status(app, st))
}

#[cfg(test)]
mod tests;
