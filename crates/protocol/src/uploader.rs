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
