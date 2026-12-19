use crate::{FileMediaInfo, LocalMediaKind, LocalMediaMetadata};
use serde::{Deserialize, Serialize};

pub const MAX_CATALOG_QUERIES: usize = 32;
pub const MAX_PUBLICATION_STATUS_IDS: usize = 100;

/// A title's stable identifiers, with an explicit episode selection for TV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIdentity {
    pub kind: LocalMediaKind,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub season: Option<u32>,
    #[serde(default)]
    pub episodes: Vec<u32>,
}

impl From<&LocalMediaMetadata> for CatalogIdentity {
    fn from(value: &LocalMediaMetadata) -> Self {
        Self {
            kind: value.kind,
            tmdb_id: value.tmdb_id,
            tvdb_id: value.tvdb_id,
            season: value.season,
            episodes: value.episodes.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogVersionsRequest {
    pub queries: Vec<CatalogIdentity>,
    /// Applied per identity. Send one identity to expand its next page.
    #[serde(default)]
    pub offset: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogVersionsResponse {
    /// One result per query, in request order.
    pub results: Vec<CatalogVersions>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogVersions {
    pub versions: Vec<CatalogVersion>,
    pub has_more: bool,
}

/// An existing version's media details. Deliberately excludes any file
/// identifiers, storage locations, NZB, hashes, and uploader details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogVersion {
    pub title: Option<String>,
    pub year: Option<i64>,
    pub season: Option<u32>,
    pub episodes: Vec<u32>,
    pub resolution: Option<String>,
    pub quality: Option<String>,
    pub quality_extra: Option<String>,
    pub edition: Option<String>,
    pub hdr: Option<String>,
    pub video: Option<String>,
    pub audio: Option<String>,
    pub audio_codecs: Option<String>,
    pub audio_channels: Option<String>,
    pub subtitles: Option<String>,
    pub media_info: Option<FileMediaInfo>,
    pub size_bytes: u64,
    pub published_at: i64,
    pub publication: PublicationReview,
}

/// Identification, Usenet verification and public visibility are independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationReview {
    pub visible_in_api: bool,
    pub verified: bool,
    pub identification_confirmed: bool,
    pub unavailable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPublicationStatusRequest {
    pub job_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPublicationStatusResponse {
    /// Only known publications belonging to the authenticated worker.
    pub publications: Vec<PublicationReviewEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationReviewEntry {
    pub job_id: String,
    pub publication: PublicationReview,
}

// ---------------------------------------------------------------------------
// Catalogue browsing («Catálogo» tab of the uploader tool).
//
// `POST /api/v1/worker/catalog-browse`: one page of titles, filtered, each
// with its versions (one per NZB). `POST /api/v1/worker/catalog-facets`: the
// values the filters can take. `POST /api/v1/worker/catalog-title-versions`:
// the further versions of one title. `POST /api/v1/worker/catalog-preview`:
// the NZB of one version, only to watch it in the app (never offered as a
// download). A coordinator without these routes answers 404: the app shows
// the tab as not available.
// ---------------------------------------------------------------------------

/// Titles per page of [`CatalogBrowseRequest`].
pub const MAX_BROWSE_PAGE_SIZE: u32 = 50;
/// Values per list filter of [`CatalogBrowseRequest`].
pub const MAX_BROWSE_FILTER_VALUES: usize = 32;
/// Versions of each title sent with a browse page; the rest are fetched with
/// [`CatalogTitleVersionsRequest`].
pub const BROWSE_VERSIONS_PER_TITLE: usize = 12;
/// Versions per page of [`CatalogTitleVersionsRequest`].
pub const TITLE_VERSIONS_PAGE: u32 = 50;

/// Order of the titles of a browse page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSort {
    /// Most recently published version first.
    #[default]
    Newest,
    Oldest,
    /// Largest version first.
    Largest,
    Smallest,
    /// Title A→Z.
    Title,
    /// Release year, newest first.
    Year,
    /// Most versions first.
    Versions,
}

/// Review state a version must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogReviewFilter {
    /// Visible in the public API.
    Visible,
    /// Not visible yet (identification or verification pending).
    Pending,
    /// Verified on Usenet.
    Verified,
    /// Declared unavailable.
    Unavailable,
}

/// How many versions (NZBs) the whole title has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogVersionsFilter {
    /// Exactly one: candidates for another quality.
    Single,
    /// Two or more.
    Multiple,
}

/// Filters of a browse page. Version filters (resolution, source, HDR,
/// codec, languages, size, review, `mine`) keep a title when one of its
/// versions passes all of them; title filters (kind, genre, year, search,
/// versions) apply to the title. Empty lists and `None` do not filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogBrowseRequest {
    pub kind: Option<LocalMediaKind>,
    /// Substring of the title, or a TMDB id.
    pub search: Option<String>,
    /// `2160p`, `1080p`, `720p`, `SD`…
    pub resolutions: Vec<String>,
    /// Source or edition qualifier: `WEB-DL`, `Remux`, `BDRip`…
    pub sources: Vec<String>,
    /// `DV`, `HDR10+`, `HDR10`, `HLG`, `HDR`; `SDR` for none.
    pub hdr: Vec<String>,
    /// `h265`, `h264`, `av1`…
    pub video_codecs: Vec<String>,
    /// ISO 639-2 (`spa`, `eng`…); a version must have all of them.
    pub audio_languages: Vec<String>,
    /// ISO 639-2; a version must have all of them.
    pub subtitle_languages: Vec<String>,
    /// TMDB genre ids; a title must have one of them.
    pub genres: Vec<u32>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    pub review: Option<CatalogReviewFilter>,
    pub versions: Option<CatalogVersionsFilter>,
    /// Only versions published by the authenticated worker.
    pub mine: bool,
    pub sort: CatalogSort,
    /// 0-based.
    pub page: u32,
    /// 1..=[`MAX_BROWSE_PAGE_SIZE`]; 0 means the maximum.
    pub page_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogBrowseResponse {
    pub titles: Vec<CatalogTitle>,
    /// Titles matching the filters.
    pub total: u64,
    pub has_more: bool,
}

/// A film or series of the catalogue with its versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogTitle {
    pub kind: LocalMediaKind,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub title: Option<String>,
    pub year: Option<i64>,
    /// TMDB poster path (`/abc.jpg`), to be put after an image base URL.
    pub poster_path: Option<String>,
    /// Genre names.
    #[serde(default)]
    pub genres: Vec<String>,
    /// Versions of the whole title (not only those passing the filters).
    pub version_count: u32,
    /// Versions passing the filters.
    pub matching_count: u32,
    /// The first [`BROWSE_VERSIONS_PER_TITLE`]: those passing the filters
    /// first, then newest first.
    pub versions: Vec<CatalogBrowseVersion>,
}

/// A version (one NZB) as listed by the catalogue tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogBrowseVersion {
    #[serde(flatten)]
    pub version: CatalogVersion,
    /// Opaque, short-lived token for [`CatalogPreviewRequest`].
    pub preview: String,
    /// Published by the authenticated worker.
    pub mine: bool,
    /// Passes the version filters of the request.
    pub matches: bool,
    /// Files of the NZB that are in the catalogue.
    pub files: u32,
}

/// Further versions of one title, all of them, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTitleVersionsRequest {
    pub kind: LocalMediaKind,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    /// Only this season (series).
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub offset: u32,
    /// Marks [`CatalogBrowseVersion::matches`] with these filters.
    #[serde(default)]
    pub filters: Option<CatalogBrowseRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogTitleVersionsResponse {
    pub versions: Vec<CatalogBrowseVersion>,
    pub has_more: bool,
}

/// No parameters yet; a JSON object so fields can be added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFacetsRequest {}

/// A value a filter can take, with the versions (or titles, for genres)
/// that have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFacetValue {
    pub value: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogGenreFacet {
    pub id: u32,
    pub name: String,
    pub count: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogFacetsResponse {
    pub resolutions: Vec<CatalogFacetValue>,
    pub sources: Vec<CatalogFacetValue>,
    pub hdr: Vec<CatalogFacetValue>,
    pub video_codecs: Vec<CatalogFacetValue>,
    pub audio_languages: Vec<CatalogFacetValue>,
    pub subtitle_languages: Vec<CatalogFacetValue>,
    pub genres: Vec<CatalogGenreFacet>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
    /// Versions (NZBs) in the catalogue tab.
    pub versions: u64,
    pub titles: u64,
    /// False while the coordinator is still indexing older versions: the
    /// tab then shows only part of the catalogue.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPreviewRequest {
    /// [`CatalogBrowseVersion::preview`].
    pub preview: String,
}

/// The NZB of a version, to be read only to watch it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogPreviewResponse {
    pub nzb_xml: String,
    /// A name for the player (title and quality); not a file name of the NZB.
    pub name: String,
}
