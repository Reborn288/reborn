use reborn_providers::SourceError;
use serde::{Deserialize, Serialize};

/// The chat a message lives in, with what is needed to ask for it again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TgPeer {
    User {
        #[serde(with = "i64_text")]
        id: i64,
        #[serde(with = "i64_text")]
        access_hash: i64,
    },
    Chat {
        #[serde(with = "i64_text")]
        id: i64,
    },
    Channel {
        #[serde(with = "i64_text")]
        id: i64,
        #[serde(with = "i64_text")]
        access_hash: i64,
    },
}

impl TgPeer {
    /// Stable text form (job keys, grouping volumes by chat).
    pub fn key(&self) -> String {
        match self {
            Self::User { id, .. } => format!("u{id}"),
            Self::Chat { id } => format!("g{id}"),
            Self::Channel { id, .. } => format!("c{id}"),
        }
    }
}

/// One file of a message: where it is and how to download it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgFileRef {
    pub peer: TgPeer,
    pub msg_id: i32,
    /// 64-bit ids travel as text: JavaScript numbers would round them.
    #[serde(with = "i64_text")]
    pub doc_id: i64,
    #[serde(with = "i64_text")]
    pub access_hash: i64,
    /// Opaque, expires; refreshed by asking for the message again.
    #[serde(with = "hex_bytes")]
    pub file_reference: Vec<u8>,
    pub dc_id: i32,
    pub size: u64,
    /// File name (untrusted text; see [`guess_name`]).
    pub name: String,
    /// Text of the message (untrusted, up to [`MAX_TEXT`] characters):
    /// channels often put the title, `[tmdbid=…]`, episode, languages and
    /// codecs there, which complete what the name and headers say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Longest message text kept with a file.
pub const MAX_TEXT: usize = 1000;

impl TgFileRef {
    /// Stable identity: chat + message (file references change).
    pub fn key(&self) -> String {
        format!("{}:{}", self.peer.key(), self.msg_id)
    }
}

/// A search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgFound {
    pub file: TgFileRef,
    /// Chat title or user name (untrusted text).
    pub chat: String,
    /// Unix seconds.
    pub date: i64,
    pub mime: String,
    /// First line of the message text, if any (untrusted text).
    pub caption: Option<String>,
}

/// Where a search continues: one offset per kind of media searched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCursor {
    pub documents: Option<Offset>,
    pub videos: Option<Offset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offset {
    pub rate: i32,
    pub peer: Option<TgPeer>,
    pub id: i32,
}

impl SearchCursor {
    /// Opaque text form for the UI.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).unwrap_or_default();
        data_encoding::BASE64URL_NOPAD.encode(&json)
    }

    pub fn decode(s: &str) -> Option<Self> {
        let bytes = data_encoding::BASE64URL_NOPAD.decode(s.as_bytes()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPage {
    pub results: Vec<TgFound>,
    /// `None` when there is nothing more.
    pub next: Option<SearchCursor>,
}

/// The linked account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgUser {
    #[serde(with = "i64_text")]
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TgError {
    /// No `api_id`/`api_hash`, or Telegram rejects them.
    #[error("telegram_api_invalid")]
    ApiInvalid,
    /// The session is not (or no longer) authorized.
    #[error("telegram_not_linked")]
    NotLinked,
    #[error("telegram_phone_invalid")]
    PhoneInvalid,
    #[error("telegram_code_invalid")]
    CodeInvalid,
    #[error("telegram_code_expired")]
    CodeExpired,
    #[error("telegram_password_invalid")]
    PasswordInvalid,
    /// The account must be created with an official app first.
    #[error("telegram_signup_required")]
    SignUpRequired,
    #[error("telegram_flood_wait")]
    Flood(u64),
    /// The message or file is gone.
    #[error("telegram_file_gone")]
    Gone,
    #[error("telegram_network: {0}")]
    Network(String),
    #[error("telegram_error: {0}")]
    Other(String),
}

impl TgError {
    /// Code shown to the user (translated by the UI).
    pub fn code(&self) -> &'static str {
        match self {
            Self::ApiInvalid => "telegram_api_invalid",
            Self::NotLinked => "telegram_not_linked",
            Self::PhoneInvalid => "telegram_phone_invalid",
            Self::CodeInvalid => "telegram_code_invalid",
            Self::CodeExpired => "telegram_code_expired",
            Self::PasswordInvalid => "telegram_password_invalid",
            Self::SignUpRequired => "telegram_signup_required",
            Self::Flood(_) => "telegram_flood_wait",
            Self::Gone => "telegram_file_gone",
            Self::Network(_) => "telegram_network",
            Self::Other(_) => "telegram_error",
        }
    }
}

impl From<TgError> for SourceError {
    fn from(e: TgError) -> Self {
        match e {
            TgError::ApiInvalid | TgError::NotLinked => SourceError::Auth(e.code().into()),
            TgError::Flood(s) => SourceError::RateLimited {
                retry_after_secs: Some(s),
            },
            TgError::Gone => SourceError::Gone(e.code().into()),
            TgError::Network(m) => SourceError::Network(m),
            other => SourceError::Temporary(other.to_string()),
        }
    }
}

/// A usable file name for a Telegram file: its own name if it has one,
/// else the first line of the message plus an extension from the MIME
/// type, else `telegram-<msg>.<ext>`.
pub fn guess_name(
    file_name: Option<&str>,
    caption: Option<&str>,
    mime: &str,
    msg_id: i32,
) -> String {
    if let Some(n) = file_name.map(str::trim).filter(|n| !n.is_empty()) {
        return sanitize(n);
    }
    let ext = match mime {
        "video/x-matroska" => "mkv",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/x-msvideo" => "avi",
        "video/webm" => "webm",
        "video/mp2t" => "ts",
        "application/x-rar-compressed" | "application/vnd.rar" => "rar",
        "application/zip" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/x-subrip" => "srt",
        _ => "bin",
    };
    let stem = caption
        .and_then(|c| c.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(|l| l.chars().take(120).collect::<String>())
        .map(|l| sanitize(&l))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| format!("telegram-{msg_id}"));
    format!("{stem}.{ext}")
}

/// One plain path component: no separators, control characters or dots alone.
fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    let mut out = String::new();
    for c in cleaned.chars() {
        if out.len() + c.len_utf8() > 255 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "telegram".into()
    } else {
        out
    }
}

/// `i64` as a JSON string (read from a string or a number).
mod i64_text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &i64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.to_string())
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Text(String),
        Number(i64),
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
        match Either::deserialize(d)? {
            Either::Number(n) => Ok(n),
            Either::Text(t) => t.trim().parse().map_err(serde::de::Error::custom),
        }
    }
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&data_encoding::HEXLOWER.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        data_encoding::HEXLOWER
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(
            guess_name(Some("Movie.2020.mkv"), None, "", 1),
            "Movie.2020.mkv"
        );
        assert_eq!(guess_name(Some("a/b\\c.mkv"), None, "", 1), "a b c.mkv");
        assert_eq!(
            guess_name(
                None,
                Some("\n  La Odisea (2026) 1080p\nmore"),
                "video/mp4",
                7
            ),
            "La Odisea (2026) 1080p.mp4"
        );
        assert_eq!(
            guess_name(None, None, "video/x-matroska", 9),
            "telegram-9.mkv"
        );
        assert_eq!(guess_name(Some(".."), None, "", 1), "telegram");
    }

    #[test]
    fn cursor_round_trip() {
        let c = SearchCursor {
            documents: Some(Offset {
                rate: 5,
                peer: Some(TgPeer::Channel {
                    id: 1,
                    access_hash: -2,
                }),
                id: 9,
            }),
            videos: None,
        };
        assert_eq!(SearchCursor::decode(&c.encode()), Some(c));
        assert_eq!(SearchCursor::decode("!!"), None);
    }

    #[test]
    fn file_ref_serde() {
        let f = TgFileRef {
            peer: TgPeer::User {
                id: 1,
                access_hash: 2,
            },
            msg_id: 3,
            doc_id: 4,
            access_hash: 5,
            file_reference: vec![0xab, 0x01],
            dc_id: 2,
            size: 10,
            name: "x.mkv".into(),
            text: None,
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains("\"ab01\""));
        assert!(json.contains("\"access_hash\":\"5\""), "{json}");
        assert_eq!(serde_json::from_str::<TgFileRef>(&json).unwrap(), f);
        assert_eq!(f.key(), "u1:3");
        // ids beyond 2^53 survive; numbers are accepted too
        let big = TgPeer::Channel {
            id: 1,
            access_hash: -8_765_432_109_876_543_210,
        };
        let text = serde_json::to_string(&big).unwrap();
        assert_eq!(serde_json::from_str::<TgPeer>(&text).unwrap(), big);
        let num: TgPeer = serde_json::from_str(r#"{"kind":"chat","id":42}"#).unwrap();
        assert_eq!(num, TgPeer::Chat { id: 42 });
    }
}
