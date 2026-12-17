//! [`TelegramApi`] over a real account, with `grammers`.

use crate::media::{MediaConnections, media_can_fallback};
use crate::session::{decode_session, encode_session};
use crate::types::{Offset, guess_name};
use crate::{
    CHUNK, SearchCursor, SearchPage, TelegramApi, TgError, TgFileRef, TgFound, TgPeer, TgUser,
};
use async_trait::async_trait;
use bytes::Bytes;
use grammers_client::media::Downloadable;
use grammers_client::sender::{
    AutoSleep, ConnectionParams, RetryContext, RetryPolicy, SenderPoolFatHandle,
};
use grammers_client::session::Session;
use grammers_client::session::storages::MemorySession;
use grammers_client::tl::Identifiable;
use grammers_client::{Client, InvocationError, SenderPool, SignInError, tl};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

/// Results asked for per kind of media and page.
const PAGE: i32 = 50;
/// A shown QR code is replaced this long before it expires.
const QR_MARGIN: i64 = 5;
/// Longest wait for one request.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Deadline for a file part. Flood waits are handled separately by the stream.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// Grammers caps its download iterator at 512 KiB. Fetch two adjacent parts
/// when the media-only path is unavailable to preserve the 1 MiB source block.
const FALLBACK_CHUNK: i32 = 512 * 1024;
const MEDIA_CONFIG_RETRY: Duration = Duration::from_secs(30);
const MEDIA_CONFIG_MAX_AGE: Duration = Duration::from_secs(30 * 60);

struct TelegramRetryPolicy(AutoSleep);

impl RetryPolicy for TelegramRetryPolicy {
    fn should_retry(&self, ctx: &RetryContext) -> ControlFlow<(), Duration> {
        if matches!(&ctx.error, InvocationError::Rpc(r)
            if r.caused_by == Some(tl::functions::upload::GetFile::CONSTRUCTOR_ID)
                && (r.is("FLOOD_WAIT") || r.is("FLOOD_PREMIUM_WAIT")))
        {
            return ControlFlow::Break(());
        }
        self.0.should_retry(ctx)
    }
}

type FileReference = Arc<tokio::sync::Mutex<Vec<u8>>>;

struct MediaConfig {
    endpoints: HashMap<i32, SocketAddr>,
    expires_at: Instant,
}

/// A connected (maybe not yet linked) account.
pub struct TelegramClient {
    client: Client,
    handle: SenderPoolFatHandle,
    session: Arc<MemorySession>,
    api_id: i32,
    api_hash: String,
    /// Fresh file references, by document id.
    refs: Mutex<HashMap<i64, FileReference>>,
    media_config: tokio::sync::Mutex<Option<MediaConfig>>,
    media: MediaConnections,
    /// The last connection reset per datacenter, shared by concurrent reads.
    download_resets: Mutex<HashMap<i32, Instant>>,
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
            retry_policy: Box::new(TelegramRetryPolicy(AutoSleep::default())),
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
            media_config: tokio::sync::Mutex::new(None),
            media: MediaConnections::default(),
            download_resets: Mutex::new(HashMap::new()),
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
                return Ok(doc.file_reference.clone());
            }
        }
        Err(TgError::Gone)
    }

    async fn media_address(&self, dc: i32) -> Option<SocketAddr> {
        let mut cached = self.media_config.lock().await;
        if let Some(config) = cached.as_ref()
            && Instant::now() < config.expires_at
        {
            return config.endpoints.get(&dc).copied();
        }

        let (endpoints, ttl) = match tokio::time::timeout(
            DOWNLOAD_TIMEOUT,
            self.client.invoke(&tl::functions::help::GetConfig {}),
        )
        .await
        {
            Ok(Ok(tl::enums::Config::Config(config))) if !config.test_mode => {
                let age = i64::from(config.expires) - i64::from(config.date);
                if age > 0 {
                    (
                        media_endpoints(config.dc_options),
                        Duration::from_secs(age as u64).min(MEDIA_CONFIG_MAX_AGE),
                    )
                } else {
                    (HashMap::new(), MEDIA_CONFIG_RETRY)
                }
            }
            _ => (HashMap::new(), MEDIA_CONFIG_RETRY),
        };
        let address = endpoints.get(&dc).copied();
        *cached = Some(MediaConfig {
            endpoints,
            expires_at: Instant::now() + ttl,
        });
        address
    }

    async fn download_chunk(&self, doc: &Doc<'_>, off: u64) -> Result<Bytes, TgError> {
        let dc = doc.file.dc_id;
        // The conventional path obtains/authorizes the key for a new DC. Media
        // sessions only reuse a key belonging to the very same datacenter.
        if let Some(auth_key) = self
            .session
            .dc_option(dc)
            .ok()
            .flatten()
            .and_then(|option| option.auth_key)
            && let Some(address) = self.media_address(dc).await
        {
            let request = tl::functions::upload::GetFile {
                precise: false,
                cdn_supported: false,
                location: doc.location(),
                offset: off as i64,
                limit: CHUNK as i32,
            };
            match self
                .media
                .get_file(dc, address, auth_key, self.api_id, &request)
                .await
            {
                Ok(bytes) => return Ok(bytes),
                Err(error) if media_can_fallback(&error) => {
                    tracing::debug!(dc, offset = off, %error, "telegram file read using RPC fallback");
                }
                Err(error) => return Err(map_error(error)),
            }
        }
        self.download_with_timeout(dc, self.download(doc, off))
            .await
    }

    async fn download(&self, doc: &Doc<'_>, off: u64) -> Result<Bytes, InvocationError> {
        let mut it = self
            .client
            .iter_download(doc)
            .chunk_size(FALLBACK_CHUNK)
            .skip_chunks(((off / CHUNK) * 2) as i32);
        let Some(mut bytes) = it.next().await? else {
            return Ok(Bytes::new());
        };
        let remaining = doc.file.size.saturating_sub(off);
        if remaining > FALLBACK_CHUNK as u64
            && bytes.len() == FALLBACK_CHUNK as usize
            && let Some(tail) = it.next().await?
        {
            bytes.extend(tail);
        }
        Ok(Bytes::from(bytes))
    }

    async fn download_with_timeout(
        &self,
        dc: i32,
        request: impl Future<Output = Result<Bytes, InvocationError>>,
    ) -> Result<Bytes, TgError> {
        let started = Instant::now();
        match tokio::time::timeout(DOWNLOAD_TIMEOUT, request).await {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(InvocationError::Dropped(reason))) => Err(TgError::Network(reason.into())),
            Ok(Err(err)) => Err(map_error(err)),
            Err(_) => {
                let mut resets = self
                    .download_resets
                    .lock()
                    .map_err(|_| TgError::Other("lock".into()))?;
                if resets.get(&dc).is_none_or(|last| *last < started) {
                    self.handle.disconnect_from_dc(dc);
                    resets.insert(dc, Instant::now());
                    tracing::warn!(dc, "telegram file request timed out; reconnecting");
                }
                Err(TgError::Network("telegram download timed out".into()))
            }
        }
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
            .map_err(|_| TgError::Other("lock".into()))?
            .entry(file.doc_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(file.file_reference.clone())))
            .clone();
        let reference = cached.lock().await.clone();
        let mut doc = Doc { file, reference };
        let first = self.download_chunk(&doc, off).await;
        if let Err(TgError::Other(err)) = &first
            && err.starts_with("FILE_REFERENCE_")
        {
            doc.reference = {
                let mut current = cached.lock().await;
                if *current == doc.reference {
                    *current = self.refresh_reference(file).await?;
                }
                current.clone()
            };
            return self.download_chunk(&doc, off).await;
        }
        if let Err(e) = &first {
            tracing::debug!(dc = file.dc_id, offset = off, error = %e, "telegram getFile");
        }
        first
    }
}

struct Doc<'a> {
    file: &'a TgFileRef,
    reference: Vec<u8>,
}

impl Doc<'_> {
    fn location(&self) -> tl::enums::InputFileLocation {
        tl::enums::InputFileLocation::InputDocumentFileLocation(
            tl::types::InputDocumentFileLocation {
                id: self.file.doc_id,
                access_hash: self.file.access_hash,
                file_reference: self.reference.clone(),
                thumb_size: String::new(),
            },
        )
    }
}

impl Downloadable for Doc<'_> {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.location())
    }
    fn size(&self) -> Option<usize> {
        usize::try_from(self.file.size).ok()
    }
    fn dc_id(&self) -> Option<i32> {
        Some(self.file.dc_id)
    }
}

fn media_endpoints(options: Vec<tl::enums::DcOption>) -> HashMap<i32, SocketAddr> {
    let mut endpoints = HashMap::<i32, SocketAddr>::new();
    for tl::enums::DcOption::Option(option) in options {
        if !option.media_only || option.cdn || option.tcpo_only || option.secret.is_some() {
            continue;
        }
        let (Ok(ip), Ok(port)) = (
            option.ip_address.parse::<IpAddr>(),
            u16::try_from(option.port),
        ) else {
            continue;
        };
        if port == 0 || !reborn_providers::net_guard::is_public_ip(ip) {
            continue;
        }
        // Match the default IPv4 preference of the conventional grammers connection.
        if endpoints
            .get(&option.id)
            .is_none_or(|current| current.is_ipv6() && ip.is_ipv4())
        {
            endpoints.insert(option.id, SocketAddr::new(ip, port));
        }
    }
    endpoints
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

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::sender::RpcError;
    use std::future::pending;
    use std::num::NonZeroU32;

    #[test]
    fn parallel_connections_only_use_public_media_endpoints() {
        let option = |id, ip: &str, media_only, cdn, tcpo_only| tl::types::DcOption {
            ipv6: ip.contains(':'),
            media_only,
            cdn,
            tcpo_only,
            r#static: false,
            this_port_only: false,
            id,
            ip_address: ip.into(),
            port: 443,
            secret: None,
        };
        let options = [
            option(1, "8.8.4.4", false, false, false),
            option(2, "2001:4860:4860::8888", true, false, false),
            option(2, "8.8.8.8", true, false, false),
            option(3, "8.8.4.4", true, true, false),
            option(4, "8.8.4.4", true, false, true),
            option(5, "127.0.0.1", true, false, false),
        ];
        let endpoints = media_endpoints(
            options
                .into_iter()
                .map(tl::enums::DcOption::Option)
                .collect(),
        );
        assert_eq!(
            endpoints,
            HashMap::from([(2, "8.8.8.8:443".parse().unwrap())])
        );
    }

    #[test]
    fn file_rate_limit_is_handled_by_the_stream() {
        let policy = TelegramRetryPolicy(AutoSleep::default());
        let mut rpc = RpcError {
            code: 420,
            name: "FLOOD_PREMIUM_WAIT".into(),
            value: Some(30),
            caused_by: Some(tl::functions::upload::GetFile::CONSTRUCTOR_ID),
        };
        let mut context = RetryContext {
            fail_count: NonZeroU32::MIN,
            slept_so_far: Duration::ZERO,
            error: InvocationError::Rpc(rpc.clone()),
        };
        assert_eq!(policy.should_retry(&context), ControlFlow::Break(()));
        assert!(matches!(
            map_error(InvocationError::Rpc(rpc.clone())),
            TgError::Flood(30)
        ));
        rpc.caused_by = Some(tl::functions::messages::SearchGlobal::CONSTRUCTOR_ID);
        context.error = InvocationError::Rpc(rpc);
        assert_eq!(
            policy.should_retry(&context),
            ControlFlow::Continue(Duration::from_secs(30))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_timeouts_reset_a_datacenter_once() {
        let client = TelegramClient::connect(1, &"0".repeat(32), None).unwrap();
        let started = Instant::now();
        let (first, second) = tokio::join!(client.download_with_timeout(2, pending()), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            client.download_with_timeout(2, pending()).await
        });
        assert_eq!(started.elapsed(), DOWNLOAD_TIMEOUT + Duration::from_secs(1));
        assert!(matches!(first, Err(TgError::Network(_))));
        assert!(matches!(second, Err(TgError::Network(_))));
        assert_eq!(
            client.download_resets.lock().unwrap()[&2],
            started + DOWNLOAD_TIMEOUT
        );
    }
}
