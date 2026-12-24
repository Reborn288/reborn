//! HTTPS transport for the movie and series resources of Stremio addons.
use reborn_core::Secret;
use reborn_providers::net_guard::{self, NetPolicy, ProxyConfig};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::Duration;
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_RESULTS: usize = 200;
const MAX_POSTER: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddonError {
    #[error("addon_url_invalid")]
    Url,
    #[error("addon_unavailable")]
    Unavailable,
    /// It asks to be left alone for a while (HTTP 429 or 403).
    #[error("addon_unavailable")]
    Refused,
    #[error("addon_invalid_response")]
    Response,
    #[error("addon_no_stream_resource")]
    NoStream,
    #[error("addon_selection_invalid")]
    Selection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Movie,
    Series,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
        }
    }

    fn from_str(raw: &str) -> Option<Self> {
        match raw {
            "movie" => Some(Self::Movie),
            "series" => Some(Self::Series),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    resources: Vec<Resource>,
    #[serde(default)]
    catalogs: Vec<Catalog>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Resource {
    Name(String),
    Object {
        name: String,
        #[serde(default)]
        types: Option<Vec<String>>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    #[serde(default)]
    extra: Vec<Extra>,
    #[serde(default)]
    extra_supported: Vec<String>,
    #[serde(default)]
    extra_required: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Extra {
    name: String,
    #[serde(default)]
    is_required: bool,
}

#[derive(Serialize, Clone)]
pub struct AddonInfo {
    name: String,
    types: Vec<Kind>,
    catalogs: Vec<CatalogInfo>,
    episode_catalog: bool,
}

impl AddonInfo {
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Serialize)]
struct CatalogInfo {
    id: String,
    kind: Kind,
    name: String,
    search: bool,
    search_required: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Title {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub poster: Option<Secret>,
}

#[derive(Deserialize, Serialize)]
pub struct Episode {
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    season: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    episode: Option<u32>,
}

#[derive(Deserialize)]
struct MetaReply {
    meta: Meta,
}

#[derive(Deserialize)]
struct Meta {
    #[serde(default)]
    videos: Vec<Episode>,
}

#[derive(Deserialize)]
struct CatalogReply {
    metas: Vec<CatalogTitle>,
}

#[derive(Deserialize)]
struct CatalogTitle {
    id: String,
    name: String,
    poster: Option<String>,
}

#[derive(Deserialize)]
struct StreamsReply {
    streams: Vec<RawStream>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStream {
    url: Option<String>,
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    behavior_hints: Option<Hints>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hints {
    proxy_headers: Option<serde_json::Value>,
    filename: Option<String>,
}

#[derive(Clone)]
pub struct StreamSource {
    pub url: Secret,
    pub name: Option<String>,
    pub description: Option<String>,
    pub filename: Option<String>,
}

pub struct Addon {
    manifest_url: Secret,
    info: AddonInfo,
}

impl Addon {
    pub fn info(&self) -> &AddonInfo {
        &self.info
    }

    pub fn manifest_url(&self) -> &Secret {
        &self.manifest_url
    }
}

pub struct Client {
    http: reqwest::Client,
    policy: NetPolicy,
}

impl Client {
    pub(crate) fn new(policy: NetPolicy, proxy: Option<&ProxyConfig>) -> Result<Self, AddonError> {
        let http =
            net_guard::guarded_client_with_proxy(policy, reborn_providers::http::USER_AGENT, proxy)
                .map_err(|_| AddonError::Unavailable)?;
        Ok(Self { http, policy })
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, AddonError> {
        let data = self
            .get_bytes(url, "application/json", MAX_RESPONSE)
            .await?;
        serde_json::from_slice(&data).map_err(|_| AddonError::Response)
    }

    /// The JSON at a public address of a Stremio service (titles, torrents),
    /// of at most `limit` bytes.
    pub async fn json<T: DeserializeOwned>(
        &self,
        url: &str,
        limit: usize,
    ) -> Result<T, AddonError> {
        let url = Url::parse(url).map_err(|_| AddonError::Url)?;
        let data = self.get_bytes(url, "application/json", limit).await?;
        serde_json::from_slice(&data).map_err(|_| AddonError::Response)
    }

    async fn get_bytes(
        &self,
        url: Url,
        accept: &'static str,
        limit: usize,
    ) -> Result<Vec<u8>, AddonError> {
        net_guard::check_url(&url, self.policy).map_err(|_| AddonError::Url)?;
        let mut reply = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, accept)
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|_| AddonError::Unavailable)?;
        if matches!(reply.status().as_u16(), 403 | 429) {
            return Err(AddonError::Refused);
        }
        if !reply.status().is_success() {
            return Err(AddonError::Unavailable);
        }
        if reply
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(AddonError::Response);
        }
        let mut data = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| AddonError::Unavailable)? {
            if chunk.len() > limit - data.len() {
                return Err(AddonError::Response);
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    /// Where a source ends after its redirects: the address of the file itself.
    pub async fn final_address(&self, source: &Secret) -> Result<String, AddonError> {
        let url = Url::parse(source.expose()).map_err(|_| AddonError::Url)?;
        net_guard::check_url(&url, self.policy).map_err(|_| AddonError::Url)?;
        let reply = self
            .http
            .get(url)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|_| AddonError::Unavailable)?;
        if !reply.status().is_success() {
            return Err(AddonError::Unavailable);
        }
        Ok(reply.url().to_string())
    }

    pub async fn connect(&self, raw: Secret) -> Result<Addon, AddonError> {
        let url = manifest_url(raw.expose(), self.policy)?;
        let manifest = self.get::<Manifest>(url.clone()).await?;
        Ok(Addon {
            manifest_url: Secret::new(url.as_str()),
            info: manifest.into_info()?,
        })
    }

    pub async fn catalog(
        &self,
        addon: &Addon,
        kind: Kind,
        catalog_id: &str,
        search: Option<&str>,
    ) -> Result<Vec<Title>, AddonError> {
        let catalog = addon
            .info
            .catalogs
            .iter()
            .find(|c| c.kind == kind && c.id == catalog_id)
            .ok_or(AddonError::Selection)?;
        let search = search.map(str::trim).filter(|s| !s.is_empty());
        match search {
            Some(s) if !catalog.search || s.len() > 512 => return Err(AddonError::Selection),
            None if catalog.search_required => return Err(AddonError::Selection),
            _ => {}
        }
        let url = resource_url(
            addon.manifest_url.expose(),
            "catalog",
            kind,
            catalog_id,
            search,
        )?;
        let reply = self.get::<CatalogReply>(url).await?;
        Ok(reply
            .metas
            .into_iter()
            .filter(|t| valid_id(&t.id) && !t.name.trim().is_empty())
            .take(MAX_RESULTS)
            .map(|t| Title {
                id: t.id,
                name: display_text(&t.name),
                poster: t
                    .poster
                    .and_then(|raw| poster_url(&raw, self.policy).ok())
                    .map(|url| Secret::new(url.as_str())),
            })
            .collect())
    }

    pub async fn poster(&self, source: &Secret) -> Result<Option<String>, AddonError> {
        let url = poster_url(source.expose(), self.policy)?;
        let bytes = self
            .get_bytes(url, "image/webp,image/png,image/jpeg,image/gif", MAX_POSTER)
            .await?;
        let Some(mime) = image_mime(&bytes) else {
            return Ok(None);
        };
        Ok(Some(format!(
            "data:{mime};base64,{}",
            data_encoding::BASE64.encode(&bytes)
        )))
    }

    pub async fn streams(
        &self,
        addon: &Addon,
        kind: Kind,
        id: &str,
    ) -> Result<(Vec<StreamSource>, usize), AddonError> {
        if !addon.info.types.contains(&kind) {
            return Err(AddonError::Selection);
        }
        let url = resource_url(addon.manifest_url.expose(), "stream", kind, id, None)?;
        let reply = self.get::<StreamsReply>(url).await?;
        let mut streams = Vec::new();
        let mut unsupported = 0;
        for raw in reply.streams {
            match raw.into_source(self.policy) {
                Some(source) if streams.len() < MAX_RESULTS => streams.push(source),
                Some(_) => {}
                None => unsupported += 1,
            }
        }
        Ok((streams, unsupported))
    }

    pub async fn episodes(&self, addon: &Addon, id: &str) -> Result<Vec<Episode>, AddonError> {
        if !addon.info.episode_catalog {
            return Err(AddonError::Selection);
        }
        let url = resource_url(addon.manifest_url.expose(), "meta", Kind::Series, id, None)?;
        let reply = self.get::<MetaReply>(url).await?;
        Ok(reply
            .meta
            .videos
            .into_iter()
            .filter(|video| valid_id(&video.id))
            .map(|mut video| {
                video.title = display_text(&video.title);
                video
            })
            .collect())
    }
}

impl Manifest {
    fn into_info(self) -> Result<AddonInfo, AddonError> {
        let types = self.resource_types("stream");
        if types.is_empty() {
            return Err(AddonError::NoStream);
        }
        let episode_catalog =
            types.contains(&Kind::Series) && self.resource_types("meta").contains(&Kind::Series);
        let catalogs = self
            .catalogs
            .into_iter()
            .filter_map(Catalog::into_info)
            .filter(|c| types.contains(&c.kind))
            .take(MAX_RESULTS)
            .collect();
        Ok(AddonInfo {
            name: display_text(&self.name),
            types,
            catalogs,
            episode_catalog,
        })
    }

    fn resource_types(&self, resource: &str) -> Vec<Kind> {
        let mut supported = Vec::new();
        for entry in &self.resources {
            let types = match entry {
                Resource::Name(name) if name == resource => &self.types,
                Resource::Object { name, types } if name == resource => {
                    types.as_ref().unwrap_or(&self.types)
                }
                _ => continue,
            };
            for kind in types.iter().filter_map(|t| Kind::from_str(t)) {
                if !supported.contains(&kind) {
                    supported.push(kind);
                }
            }
        }
        supported
    }
}

impl Catalog {
    fn into_info(self) -> Option<CatalogInfo> {
        let kind = Kind::from_str(&self.kind)?;
        let mut required = self.extra_required.iter().map(String::as_str).chain(
            self.extra
                .iter()
                .filter(|e| e.is_required)
                .map(|e| e.name.as_str()),
        );
        let search_required = required.clone().any(|name| name == "search");
        if !valid_id(&self.id) || required.any(|name| name != "search") {
            return None;
        }
        let search = search_required
            || self.extra.iter().any(|e| e.name == "search")
            || self.extra_supported.iter().any(|e| e == "search");
        Some(CatalogInfo {
            name: display_text(self.name.as_deref().unwrap_or(&self.id)),
            id: self.id,
            kind,
            search,
            search_required,
        })
    }
}

impl RawStream {
    fn into_source(self, policy: NetPolicy) -> Option<StreamSource> {
        let raw = self.url?;
        let url = Url::parse(&raw).ok()?;
        let path = url.path().to_ascii_lowercase();
        let needs_headers = self
            .behavior_hints
            .as_ref()
            .is_some_and(|hints| hints.proxy_headers.is_some());
        if net_guard::check_url(&url, policy).is_err()
            || [".m3u8", ".m3u", ".mpd", ".nzb"]
                .iter()
                .any(|ext| path.ends_with(ext))
            || needs_headers
        {
            return None;
        }
        let filename = self.behavior_hints.and_then(|hints| hints.filename);
        let description = self.description.or(self.title).map(|d| display_text(&d));
        let name = self
            .name
            .or_else(|| filename.clone())
            .map(|n| display_text(&n))
            .filter(|n| !n.is_empty());
        Some(StreamSource {
            url: Secret::new(url.as_str()),
            name,
            description,
            filename,
        })
    }
}

fn poster_url(raw: &str, policy: NetPolicy) -> Result<Url, AddonError> {
    let url = Url::parse(raw).map_err(|_| AddonError::Url)?;
    net_guard::check_url(&url, policy).map_err(|_| AddonError::Url)?;
    Ok(url)
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

fn display_text(raw: &str) -> String {
    reborn_core::redact(&raw.split_whitespace().collect::<Vec<_>>().join(" "))
        .chars()
        .take(450)
        .collect()
}

fn manifest_url(raw: &str, policy: NetPolicy) -> Result<Url, AddonError> {
    let raw = raw.trim();
    if raw.len() > 16 * 1024 {
        return Err(AddonError::Url);
    }
    let raw = match raw.strip_prefix("stremio://") {
        Some(rest) => format!("https://{rest}"),
        None => raw.to_owned(),
    };
    let mut url = Url::parse(&raw).map_err(|_| AddonError::Url)?;
    net_guard::check_url(&url, policy).map_err(|_| AddonError::Url)?;
    if !url.path().ends_with("/manifest.json") {
        return Err(AddonError::Url);
    }
    url.set_fragment(None);
    Ok(url)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', '%', '?', '#'])
        && !id.chars().any(char::is_control)
}

fn resource_url(
    manifest: &str,
    resource: &str,
    kind: Kind,
    id: &str,
    search: Option<&str>,
) -> Result<Url, AddonError> {
    if !valid_id(id) {
        return Err(AddonError::Selection);
    }
    let mut url = Url::parse(manifest).map_err(|_| AddonError::Url)?;
    let file = format!("{id}.json");
    let mut segments = url.path_segments_mut().map_err(|_| AddonError::Url)?;
    segments.pop().extend([resource, kind.as_str()]);
    if search.is_some() {
        segments.push(id);
    } else {
        segments.push(&file);
    }
    drop(segments);
    if let Some(search) = search {
        let encoded: String = url::form_urlencoded::byte_serialize(search.as_bytes()).collect();
        let path = format!("{}/search={}.json", url.path(), encoded.replace('+', "%20"));
        url.set_path(&path);
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_testkit::http_origin::{FileSpec, HttpOrigin};

    #[tokio::test]
    async fn posters_use_guarded_raster_responses_and_a_size_limit() {
        let origin = HttpOrigin::start().await;
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let url = origin.add("cover", FileSpec::from_bytes(gif.as_slice()));
        let local = Client::new(NetPolicy::LOCAL_TESTING, None).unwrap();
        let strict = Client::new(NetPolicy::STRICT, None).unwrap();
        assert_eq!(
            strict.poster(&Secret::new(&url)).await,
            Err(AddonError::Url)
        );
        assert_eq!(
            local.poster(&Secret::new(url)).await.unwrap(),
            Some(format!(
                "data:image/gif;base64,{}",
                data_encoding::BASE64.encode(gif)
            ))
        );
        let svg = origin.add("vector.svg", FileSpec::from_bytes("<svg/>"));
        assert_eq!(local.poster(&Secret::new(svg)).await.unwrap(), None);
        let big = origin.add("big.png", FileSpec::new(MAX_POSTER as u64 + 1, 0));
        assert_eq!(
            local.poster(&Secret::new(big)).await,
            Err(AddonError::Response)
        );
    }

    #[test]
    fn uses_configured_path_and_query_for_all_resources() {
        let manifest = manifest_url(
            "stremio://addon.example/config%3Ddemo/manifest.json?key=demo",
            NetPolicy::STRICT,
        )
        .unwrap();
        let stream =
            resource_url(manifest.as_str(), "stream", Kind::Series, "tt123:2:5", None).unwrap();
        assert_eq!(
            stream.as_str(),
            "https://addon.example/config%3Ddemo/stream/series/tt123:2:5.json?key=demo"
        );
        let catalog = resource_url(
            manifest.as_str(),
            "catalog",
            Kind::Movie,
            "films",
            Some("A & B=fiñ/C+"),
        )
        .unwrap();
        assert_eq!(
            catalog.as_str(),
            "https://addon.example/config%3Ddemo/catalog/movie/films/search=A%20%26%20B%3Dfi%C3%B1%2FC%2B.json?key=demo"
        );
        let catalog =
            resource_url(manifest.as_str(), "catalog", Kind::Movie, "films", None).unwrap();
        assert_eq!(catalog.path(), "/config%3Ddemo/catalog/movie/films.json");
    }

    #[test]
    fn manifest_respects_stream_types_and_catalog_requirements() {
        let manifest: Manifest = serde_json::from_str(r#"{
            "name": "Demo",
            "types": ["movie", "series", "tv"],
            "resources": ["catalog", {"name":"stream","types":["series"]}],
            "catalogs": [
                {"type":"movie","id":"movies","name":"Movies"},
                {"type":"series","id":"shows","name":"Shows","extra":[{"name":"search","isRequired":true},{"name":"genre"}]},
                {"type":"series","id":"genre","name":"Genre","extra":[{"name":"genre","isRequired":true}]}
            ]
        }"#).unwrap();
        let info = manifest.into_info().unwrap();
        assert!(info.types == [Kind::Series]);
        assert_eq!(info.catalogs.len(), 1);
        assert!(info.catalogs[0].search_required && info.catalogs[0].search);
    }

    #[test]
    fn validates_manifest_and_offers_only_direct_supported_sources() {
        for raw in [
            "http://addon.example/manifest.json",
            "https://127.0.0.1/manifest.json",
            "https://addon.example/configure",
            "https://user:pass@addon.example/manifest.json",
        ] {
            assert_eq!(manifest_url(raw, NetPolicy::STRICT), Err(AddonError::Url));
        }
        for raw in [
            r#"{"infoHash":"demo"}"#,
            r#"{"url":"https://127.0.0.1/movie.mkv"}"#,
            r#"{"url":"https://media.example/movie.m3u8?x=1"}"#,
            r#"{"url":"https://media.example/movie.mkv","behaviorHints":{"proxyHeaders":{"request":{"X-Test":"demo"}}}}"#,
        ] {
            let stream: RawStream = serde_json::from_str(raw).unwrap();
            assert!(stream.into_source(NetPolicy::STRICT).is_none());
        }
        let stream: RawStream = serde_json::from_str(
            r#"{"url":"https://media.example/secret/file.mkv?key=demo","name":"HTTPS 1080p"}"#,
        )
        .unwrap();
        let source = stream.into_source(NetPolicy::STRICT).unwrap();
        assert_eq!(source.name.as_deref(), Some("HTTPS 1080p"));
        assert_eq!(
            source.url.expose(),
            "https://media.example/secret/file.mkv?key=demo"
        );
    }

    #[tokio::test]
    async fn a_source_ends_where_it_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0; 2048];
                let n = socket.read(&mut request).await.unwrap_or(0);
                let reply = if request[..n].starts_with(b"GET /key/play/1 ") {
                    "302 Found\r\nLocation: /file/video.mkv"
                } else if request[..n].starts_with(b"GET /file/video.mkv ") {
                    "206 Partial Content"
                } else {
                    "404 Not Found"
                };
                let reply =
                    format!("HTTP/1.1 {reply}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        let client = Client::new(NetPolicy::LOCAL_TESTING, None).unwrap();
        let end = client
            .final_address(&Secret::new(format!("{base}/key/play/1")))
            .await;
        assert_eq!(end.unwrap(), format!("{base}/file/video.mkv"));
        let gone = client
            .final_address(&Secret::new(format!("{base}/no")))
            .await;
        assert!(gone.is_err());
    }

    #[tokio::test]
    async fn connects_with_guarded_client_and_caps_manifest_body() {
        let origin = HttpOrigin::start().await;
        let mut fixture = FileSpec::from_bytes(
            r#"{"name":"Sample addon","types":["movie"],"resources":["stream"]}"#,
        );
        fixture.expected_user_agent = Some(reborn_providers::http::USER_AGENT);
        let url = origin.add("manifest.json", fixture);
        let client = Client::new(NetPolicy::LOCAL_TESTING, None).unwrap();
        let addon = client.connect(Secret::new(&url)).await.unwrap();
        assert_eq!(addon.info().name, "Sample addon");

        origin.add("manifest.json", FileSpec::new(MAX_RESPONSE as u64 + 1, 0));
        assert!(matches!(
            client.connect(Secret::new(url)).await,
            Err(AddonError::Response)
        ));
    }
}
