//! The titles of «Buscar enlaces»: finding one, and its seasons.

use super::*;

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

/// The elements of a list that are as expected: a service that changes one of
/// them does not spoil the rest.
pub(super) fn lenient<'de, D, T>(from: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let all = Option::<Vec<serde_json::Value>>::deserialize(from)?.unwrap_or_default();
    let read = |v| serde_json::from_value(v).ok();
    Ok(all.into_iter().filter_map(read).collect())
}

#[derive(Deserialize)]
struct Metas {
    #[serde(default, deserialize_with = "lenient")]
    metas: Vec<Meta>,
}

#[derive(Deserialize)]
pub(super) struct MetaReply {
    #[serde(default)]
    pub(super) meta: Option<Meta>,
}

#[derive(Deserialize)]
pub(super) struct Meta {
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
    #[serde(default, deserialize_with = "lenient")]
    pub(super) videos: Vec<Video>,
}

#[derive(Deserialize)]
pub(super) struct Video {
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

pub(super) fn kind_name(kind: Kind) -> &'static str {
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
    let reply: Metas = json(app, url.as_str())
        .await
        .map_err(|_| "links_titles_down")?;
    Ok(reply
        .metas
        .iter()
        .filter(|m| is_imdb(&m.id) && !m.name.is_empty())
        .take(MAX_TITLES)
        .map(|m| m.title(kind))
        .collect())
}

pub(super) fn media_kind(kind: Kind) -> MediaKind {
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

pub(super) fn seasons_of(videos: Vec<Video>) -> Vec<Season> {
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
