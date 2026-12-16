//! [`TelegramApi`] over a real account, with `grammers`.

use crate::session::{decode_session, encode_session};
use crate::types::{Offset, guess_name};
use crate::{
    CHUNK, SearchCursor, SearchPage, TelegramApi, TgError, TgFileRef, TgFound, TgPeer, TgUser,
};
use async_trait::async_trait;
use bytes::Bytes;
use grammers_client::media::Downloadable;
use grammers_client::sender::{ConnectionParams, SenderPoolFatHandle};
use grammers_client::session::storages::MemorySession;
use grammers_client::{Client, InvocationError, SenderPool, SignInError, tl};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Results asked for per kind of media and page.
const PAGE: i32 = 50;
/// A shown QR code is replaced this long before it expires.
const QR_MARGIN: i64 = 5;
/// Longest wait for one request.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// A connected (maybe not yet linked) account.
pub struct TelegramClient {
    client: Client,
    handle: SenderPoolFatHandle,
    session: Arc<MemorySession>,
    api_id: i32,
    api_hash: String,
    /// Fresh file references, by document id.
    refs: Mutex<HashMap<i64, Vec<u8>>>,
    /// The QR code being shown: URL and expiry (unix seconds).
    qr: Mutex<Option<(String, i64)>>,
}

/// Phone login waiting for the code.
pub struct PhoneLogin(grammers_client::client::LoginToken);

/// Login waiting for the two-step verification password.
pub struct PendingPassword(grammers_client::client::PasswordToken);

impl PendingPassword {
    pub fn hint(&self) -> Option<String> {
        self.0.hint().map(str::to_string)
    }
}

pub enum LoginStep {
    Done(TgUser),
    Password(PendingPassword),
    /// The password was wrong: try again with this one.
    WrongPassword(PendingPassword),
}

pub enum QrStep {
    /// Show this `tg://login` URL as a QR code; it expires at `expires`.
    Show {
        url: String,
        expires: i64,
    },
    Done(TgUser),
    Password(PendingPassword),
}

impl Drop for TelegramClient {
    fn drop(&mut self) {
        self.handle.quit();
    }
}

impl TelegramClient {
    /// Connects lazily (the first request opens the connection) with the
    /// user's `api_id`/`api_hash` and a saved session, if any. Must be
    /// called inside a Tokio runtime.
    pub fn connect(api_id: i32, api_hash: &str, session: Option<&str>) -> Result<Self, TgError> {
        if api_id <= 0 || api_hash.trim().len() != 32 {
            return Err(TgError::ApiInvalid);
        }
        let session = Arc::new(decode_session(session));
        let params = ConnectionParams {
            device_model: "Reborn".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        let pool = SenderPool::with_configuration(Arc::clone(&session), api_id, params);
        let handle = pool.handle.clone();
        let client = Client::new(pool.handle);
        tokio::spawn(pool.runner.run());
        // updates are not used: the receiver is dropped and they are discarded
        drop(pool.updates);
        Ok(Self {
            client,
            handle,
            session,
            api_id,
            api_hash: api_hash.trim().to_string(),
            refs: Mutex::new(HashMap::new()),
            qr: Mutex::new(None),
        })
    }

    /// The session to keep (keychain) once linked.
    pub fn export_session(&self) -> Option<String> {
        encode_session(&self.session)
    }

    pub async fn is_authorized(&self) -> Result<bool, TgError> {
        timeout(self.client.is_authorized()).await
    }

    pub async fn me(&self) -> Result<TgUser, TgError> {
        let me = timeout(self.client.get_me()).await?;
        user_of(&me.raw).ok_or(TgError::NotLinked)
    }

    /// Sends the login code to the Telegram apps (or SMS) of `phone`.
    pub async fn send_code(&self, phone: &str) -> Result<PhoneLogin, TgError> {
        let phone: String = phone
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '+')
            .collect();
        if phone.trim_start_matches('+').len() < 5 {
            return Err(TgError::PhoneInvalid);
        }
        timeout(self.client.request_login_code(&phone, &self.api_hash))
            .await
            .map(PhoneLogin)
    }

    pub async fn sign_in(&self, login: &PhoneLogin, code: &str) -> Result<LoginStep, TgError> {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        match tokio::time::timeout(CALL_TIMEOUT, self.client.sign_in(&login.0, &code)).await {
            Err(_) => Err(TgError::Network("timeout".into())),
            Ok(Ok(_)) => Ok(LoginStep::Done(self.me().await?)),
            Ok(Err(SignInError::PasswordRequired(t))) => {
                Ok(LoginStep::Password(PendingPassword(t)))
            }
            Ok(Err(e)) => Err(sign_in_error(e)),
        }
    }

    /// Finishes a login that asked for the password. A wrong password
    /// gives back a new [`PendingPassword`] to try again.
    pub async fn check_password(
        &self,
        pending: PendingPassword,
        password: &str,
    ) -> Result<LoginStep, TgError> {
        match tokio::time::timeout(
            CALL_TIMEOUT,
            self.client.check_password(pending.0, password),
        )
        .await
        {
            Err(_) => Err(TgError::Network("timeout".into())),
            Ok(Ok(_)) => Ok(LoginStep::Done(self.me().await?)),
            Ok(Err(SignInError::InvalidPassword(t))) => {
                Ok(LoginStep::WrongPassword(PendingPassword(t)))
            }
            Ok(Err(e)) => Err(sign_in_error(e)),
        }
    }

    /// One step of the QR login: call it every few seconds while the code
    /// is shown. It keeps the same URL until it is about to expire.
    pub async fn qr_step(&self) -> Result<QrStep, TgError> {
        use tl::enums::auth::LoginToken as T;
        let export = tl::functions::auth::ExportLoginToken {
            api_id: self.api_id,
            api_hash: self.api_hash.clone(),
            except_ids: Vec::new(),
        };
        let r = match tokio::time::timeout(CALL_TIMEOUT, self.client.invoke(&export)).await {
            Err(_) => return Err(TgError::Network("timeout".into())),
            Ok(r) => r,
        };
        let token = match r {
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                return Ok(QrStep::Password(self.password_token().await?));
            }
            Err(e) => return Err(map_error(e)),
            Ok(t) => t,
        };
        let token = match token {
            T::MigrateTo(m) => {
                self.handle.disconnect_from_dc(self.home_dc());
                use grammers_client::session::Session;
                self.session
                    .set_home_dc_id(m.dc_id)
                    .await
                    .map_err(|e| TgError::Other(e.to_string()))?;
                let import = tl::functions::auth::ImportLoginToken { token: m.token };
                match timeout(self.client.invoke(&import)).await {
                    Err(TgError::Other(m)) if m == "SESSION_PASSWORD_NEEDED" => {
                        return Ok(QrStep::Password(self.password_token().await?));
                    }
                    r => r?,
                }
            }
            t => t,
        };
        match token {
            T::Token(t) => {
                let now = now();
                let mut qr = self.qr.lock().map_err(|_| TgError::Other("lock".into()))?;
                let keep = qr.as_ref().is_some_and(|(_, exp)| *exp - QR_MARGIN > now);
                if !keep {
                    let url = format!(
                        "tg://login?token={}",
                        data_encoding::BASE64URL_NOPAD.encode(&t.token)
                    );
                    *qr = Some((url, i64::from(t.expires)));
                }
                let (url, expires) = qr.clone().unwrap_or_default();
                Ok(QrStep::Show { url, expires })
            }
            T::Success(s) => match s.authorization {
                tl::enums::auth::Authorization::Authorization(_) => {
                    Ok(QrStep::Done(self.me().await?))
                }
                tl::enums::auth::Authorization::SignUpRequired(_) => Err(TgError::SignUpRequired),
            },
            T::MigrateTo(_) => Err(TgError::Other("qr_migrate_loop".into())),
        }
    }

    /// Closes the session on Telegram too (it disappears from «Devices»).
    pub async fn log_out(&self) -> Result<(), TgError> {
        timeout(self.client.sign_out()).await.map(|_| ())
    }

    fn home_dc(&self) -> i32 {
        use grammers_client::session::Session;
        self.session.home_dc_id().unwrap_or(2)
    }

    async fn password_token(&self) -> Result<PendingPassword, TgError> {
        let tl::enums::account::Password::Password(p) =
            timeout(self.client.invoke(&tl::functions::account::GetPassword {})).await?;
        Ok(PendingPassword(
            grammers_client::client::PasswordToken::new(p),
        ))
    }

    async fn search_one(
        &self,
        query: &str,
        filter: tl::enums::MessagesFilter,
        offset: Option<&Offset>,
    ) -> Result<(Vec<TgFound>, Option<Offset>), TgError> {
        let req = tl::functions::messages::SearchGlobal {
            broadcasts_only: false,
            groups_only: false,
            users_only: false,
            folder_id: None,
            community: None,
            q: query.to_string(),
            filter,
            min_date: 0,
            max_date: 0,
            offset_rate: offset.map_or(0, |o| o.rate),
            offset_peer: offset
                .and_then(|o| o.peer.as_ref())
                .map_or(tl::enums::InputPeer::Empty, input_peer),
            offset_id: offset.map_or(0, |o| o.id),
            limit: PAGE,
        };
        let res = timeout(self.client.invoke(&req)).await?;
        Ok(parse_messages(res))
    }

    async fn refresh_reference(&self, file: &TgFileRef) -> Result<Vec<u8>, TgError> {
        use tl::enums::messages::Messages as M;
        let id = vec![tl::enums::InputMessage::Id(tl::types::InputMessageId {
            id: file.msg_id,
        })];
        let res = match &file.peer {
            TgPeer::Channel {
                id: channel_id,
                access_hash,
            } => {
                let req = tl::functions::channels::GetMessages {
                    channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                        channel_id: *channel_id,
                        access_hash: *access_hash,
                    }),
                    id,
                };
                timeout(self.client.invoke(&req)).await?
            }
            _ => {
                timeout(
                    self.client
                        .invoke(&tl::functions::messages::GetMessages { id }),
                )
                .await?
            }
        };
        let messages = match res {
            M::Messages(m) => m.messages,
            M::Slice(m) => m.messages,
            M::ChannelMessages(m) => m.messages,
            M::NotModified(_) => Vec::new(),
        };
        for m in messages {
            if let Some(doc) = message_document(&m)
                && doc.id == file.doc_id
            {
                if doc.size as u64 != file.size {
                    return Err(TgError::Gone);
                }
                self.refs
                    .lock()
                    .map_err(|_| TgError::Other("lock".into()))?
                    .insert(doc.id, doc.file_reference.clone());
                return Ok(doc.file_reference.clone());
            }
        }
        Err(TgError::Gone)
    }

    async fn download(
        &self,
        file: &TgFileRef,
        reference: Vec<u8>,
        off: u64,
    ) -> Result<Bytes, InvocationError> {
        let doc = Doc { file, reference };
        let mut it = self
            .client
            .iter_download(&doc)
            .chunk_size(CHUNK as i32)
            .skip_chunks((off / CHUNK) as i32);
        Ok(it.next().await?.map(Bytes::from).unwrap_or_default())
    }
}

#[async_trait]
impl TelegramApi for TelegramClient {
    async fn search(
        &self,
        query: &str,
        cursor: Option<&SearchCursor>,
    ) -> Result<SearchPage, TgError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchPage::default());
        }
        let mut next = SearchCursor::default();
        let mut results = Vec::new();
        let kinds = [
            (
                tl::enums::MessagesFilter::InputMessagesFilterDocument,
                cursor.map(|c| &c.documents),
                0,
            ),
            (
                tl::enums::MessagesFilter::InputMessagesFilterVideo,
                cursor.map(|c| &c.videos),
                1,
            ),
        ];
        for (filter, offset, kind) in kinds {
            // with a cursor, a kind without an offset is already exhausted
            let offset = match offset {
                Some(None) => continue,
                Some(Some(o)) => Some(o),
                None => None,
            };
            let (found, more) = self.search_one(query, filter, offset).await?;
            results.extend(found);
            if kind == 0 {
                next.documents = more;
            } else {
                next.videos = more;
            }
        }
        let mut seen = std::collections::HashSet::new();
        results.retain(|r: &TgFound| seen.insert(r.file.key()));
        results.sort_by_key(|r| std::cmp::Reverse(r.date));
        let has_more = next.documents.is_some() || next.videos.is_some();
        Ok(SearchPage {
            results,
            next: has_more.then_some(next),
        })
    }

    async fn read_chunk(&self, file: &TgFileRef, off: u64) -> Result<Bytes, TgError> {
        let cached = self
            .refs
            .lock()
            .ok()
            .and_then(|r| r.get(&file.doc_id).cloned());
        let reference = cached.unwrap_or_else(|| file.file_reference.clone());
        let first = tokio::time::timeout(CALL_TIMEOUT, self.download(file, reference, off)).await;
        match first {
            Err(_) => Err(TgError::Network("timeout".into())),
            Ok(Ok(b)) => Ok(b),
            Ok(Err(e)) if e.is("FILE_REFERENCE_*") => {
                let fresh = self.refresh_reference(file).await?;
                timeout(self.download(file, fresh, off)).await
            }
            Ok(Err(e)) => {
                tracing::debug!(dc = file.dc_id, offset = off, error = %e, "telegram getFile");
                Err(map_error(e))
            }
        }
    }
}

struct Doc<'a> {
    file: &'a TgFileRef,
    reference: Vec<u8>,
}

impl Downloadable for Doc<'_> {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(tl::enums::InputFileLocation::InputDocumentFileLocation(
            tl::types::InputDocumentFileLocation {
                id: self.file.doc_id,
                access_hash: self.file.access_hash,
                file_reference: self.reference.clone(),
                thumb_size: String::new(),
            },
        ))
    }
    fn size(&self) -> Option<usize> {
        usize::try_from(self.file.size).ok()
    }
    fn dc_id(&self) -> Option<i32> {
        Some(self.file.dc_id)
    }
}

async fn timeout<T>(f: impl Future<Output = Result<T, InvocationError>>) -> Result<T, TgError> {
    match tokio::time::timeout(CALL_TIMEOUT, f).await {
        Err(_) => Err(TgError::Network("timeout".into())),
        Ok(r) => r.map_err(map_error),
    }
}

fn sign_in_error(e: SignInError) -> TgError {
    match e {
        SignInError::SignUpRequired => TgError::SignUpRequired,
        SignInError::InvalidCode => TgError::CodeInvalid,
        SignInError::InvalidPassword(_) => TgError::PasswordInvalid,
        SignInError::PasswordRequired(_) => TgError::Other("password_required".into()),
        SignInError::Other(e) => map_error(e),
    }
}

fn map_error(e: InvocationError) -> TgError {
    match e {
        InvocationError::Rpc(r) => {
            if r.code == 401 {
                return TgError::NotLinked;
            }
            if r.is("FLOOD_WAIT") || r.is("FLOOD_PREMIUM_WAIT") {
                return TgError::Flood(r.value.unwrap_or(30) as u64);
            }
            match r.name.as_str() {
                "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => TgError::ApiInvalid,
                "PHONE_CODE_EXPIRED" => TgError::CodeExpired,
                "PASSWORD_HASH_INVALID" => TgError::PasswordInvalid,
                n if n.starts_with("PHONE_CODE_") => TgError::CodeInvalid,
                n if n.starts_with("PHONE_NUMBER_") => TgError::PhoneInvalid,
                "MSG_ID_INVALID" | "CHANNEL_PRIVATE" | "CHANNEL_INVALID" | "FILE_ID_INVALID"
                | "LOCATION_INVALID" | "PEER_ID_INVALID" => TgError::Gone,
                n => TgError::Other(n.to_string()),
            }
        }
        InvocationError::Io(e) => TgError::Network(e.to_string()),
        InvocationError::Transport(e) => TgError::Network(e.to_string()),
        other => TgError::Other(other.to_string()),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn input_peer(p: &TgPeer) -> tl::enums::InputPeer {
    match *p {
        TgPeer::User { id, access_hash } => tl::enums::InputPeer::User(tl::types::InputPeerUser {
            user_id: id,
            access_hash,
        }),
        TgPeer::Chat { id } => tl::enums::InputPeer::Chat(tl::types::InputPeerChat { chat_id: id }),
        TgPeer::Channel { id, access_hash } => {
            tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: id,
                access_hash,
            })
        }
    }
}

fn user_of(u: &tl::enums::User) -> Option<TgUser> {
    let tl::enums::User::User(u) = u else {
        return None;
    };
    let name = [u.first_name.as_deref(), u.last_name.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    Some(TgUser {
        id: u.id,
        name,
        username: u.username.clone(),
    })
}

fn message_document(m: &tl::enums::Message) -> Option<&tl::types::Document> {
    let tl::enums::Message::Message(m) = m else {
        return None;
    };
    let Some(tl::enums::MessageMedia::Document(d)) = &m.media else {
        return None;
    };
    match d.document.as_ref()? {
        tl::enums::Document::Document(doc) => Some(doc),
        _ => None,
    }
}

/// Files of a `messages.Messages` answer, and where the next page starts.
fn parse_messages(res: tl::enums::messages::Messages) -> (Vec<TgFound>, Option<Offset>) {
    use tl::enums::messages::Messages as M;
    let (messages, chats, users, next_rate, more) = match res {
        M::Messages(m) => (m.messages, m.chats, m.users, None, false),
        M::Slice(m) => {
            let more = m.messages.len() as i32 >= PAGE;
            (m.messages, m.chats, m.users, m.next_rate, more)
        }
        M::ChannelMessages(m) => {
            let more = m.messages.len() as i32 >= PAGE;
            (m.messages, m.chats, m.users, None, more)
        }
        M::NotModified(_) => return (Vec::new(), None),
    };
    let mut peers: HashMap<String, (TgPeer, String)> = HashMap::new();
    for c in chats {
        match c {
            tl::enums::Chat::Chat(c) => {
                peers.insert(format!("g{}", c.id), (TgPeer::Chat { id: c.id }, c.title));
            }
            tl::enums::Chat::Channel(c) => {
                let p = TgPeer::Channel {
                    id: c.id,
                    access_hash: c.access_hash.unwrap_or_default(),
                };
                peers.insert(format!("c{}", c.id), (p, c.title));
            }
            _ => {}
        }
    }
    for u in users {
        if let tl::enums::User::User(raw) = &u {
            let p = TgPeer::User {
                id: raw.id,
                access_hash: raw.access_hash.unwrap_or_default(),
            };
            let name = user_of(&u).map(|u| u.name).unwrap_or_default();
            peers.insert(format!("u{}", raw.id), (p, name));
        }
    }
    let mut out = Vec::new();
    let mut last: Option<(TgPeer, i32)> = None;
    for m in &messages {
        let tl::enums::Message::Message(msg) = m else {
            continue;
        };
        let key = match &msg.peer_id {
            tl::enums::Peer::User(p) => format!("u{}", p.user_id),
            tl::enums::Peer::Chat(p) => format!("g{}", p.chat_id),
            tl::enums::Peer::Channel(p) => format!("c{}", p.channel_id),
        };
        let Some((peer, chat)) = peers.get(&key).cloned() else {
            continue;
        };
        last = Some((peer.clone(), msg.id));
        let Some(doc) = message_document(m) else {
            continue;
        };
        let file_name = doc.attributes.iter().find_map(|a| match a {
            tl::enums::DocumentAttribute::Filename(f) => Some(f.file_name.as_str()),
            _ => None,
        });
        let text = msg.message.trim();
        let text = (!text.is_empty()).then(|| {
            text.chars()
                .take(crate::types::MAX_TEXT)
                .collect::<String>()
        });
        let caption = msg
            .message
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| l.chars().take(200).collect::<String>());
        let name = guess_name(file_name, caption.as_deref(), &doc.mime_type, msg.id);
        out.push(TgFound {
            file: TgFileRef {
                peer,
                msg_id: msg.id,
                doc_id: doc.id,
                access_hash: doc.access_hash,
                file_reference: doc.file_reference.clone(),
                dc_id: doc.dc_id,
                size: doc.size.max(0) as u64,
                name,
                text,
            },
            chat,
            date: i64::from(msg.date),
            mime: doc.mime_type.clone(),
            caption,
        });
    }
    let next = match (more, last) {
        (true, Some((peer, id))) => Some(Offset {
            rate: next_rate.unwrap_or(0),
            peer: Some(peer),
            id,
        }),
        _ => None,
    };
    (out, next)
}
