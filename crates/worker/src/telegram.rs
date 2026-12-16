//! The user's linked Telegram account (Ajustes → Telegram) and the search
//! of «Subir».
//!
//! Two secrets, never in `worker.json`: `telegram.api` (`<api_id>:<api_hash>`
//! from my.telegram.org) and `telegram.session` (the linked session). They go
//! to the keychain; without one (a server), to owner-only files in the data
//! folder, like the coordinator token. `REBORN_TELEGRAM_API[_FILE]` and
//! `REBORN_TELEGRAM_SESSION[_FILE]` work as for every other secret.
//!
//! One connected client is kept and shared by searches and uploads.

use crate::runner::{WorkerContext, WorkerError};
use reborn_core::Secret;
use reborn_provider_telegram::{
    LoginStep, PendingPassword, PhoneLogin, QrStep, SearchCursor, TelegramApi, TelegramClient,
    TgError, TgFound, TgUser, qr_svg,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub const API_SECRET: &str = "telegram.api";
pub const SESSION_SECRET: &str = "telegram.session";

/// What Ajustes shows.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TelegramStatus {
    /// `api_id`/`api_hash` saved.
    pub api_configured: bool,
    /// The saved `api_id` (not secret), to show it.
    pub api_id: Option<i32>,
    /// A session is saved (it may still have been closed from another device).
    pub linked: bool,
    pub account: Option<TgUser>,
}

/// The next thing the login asks for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum TelegramLogin {
    /// Scan this code with Telegram (Ajustes → Dispositivos → Vincular).
    Qr {
        url: String,
        svg: String,
        expires: i64,
    },
    /// Type the code Telegram sent.
    Code,
    /// Two-step verification password; `wrong` after a failed try.
    Password {
        hint: Option<String>,
        wrong: bool,
    },
    Done {
        account: TgUser,
    },
}

/// One page of search results for the UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelegramSearchPage {
    pub results: Vec<TgFound>,
    /// Pass it back to get the next page.
    pub next: Option<String>,
}

enum Pending {
    Qr,
    Phone(PhoneLogin),
    Password(PendingPassword),
}

#[derive(Default)]
struct State {
    /// `(api text, client)`: rebuilt when the API values change.
    client: Option<(String, Arc<TelegramClient>)>,
    /// The client used for a login in progress (fresh session).
    login: Option<(Arc<TelegramClient>, Pending)>,
    account: Option<TgUser>,
    /// The last session text saved, to save again only on change.
    saved_session: Option<String>,
}

/// Shared by every context of the process (kept across reloads).
#[derive(Default)]
pub struct TelegramHub {
    state: Mutex<State>,
}

fn tg(e: TgError) -> WorkerError {
    WorkerError::Other(e.code().into())
}

/// `<api_id>:<api_hash>` → parts.
fn parse_api(text: &str) -> Option<(i32, String)> {
    let (id, hash) = text.trim().split_once(':')?;
    let id: i32 = id.trim().parse().ok().filter(|i| *i > 0)?;
    let hash = hash.trim().to_ascii_lowercase();
    (hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some((id, hash))
}

impl WorkerContext {
    fn telegram_file(&self, name: &str) -> PathBuf {
        self.paths.data_dir.join(name)
    }

    fn telegram_load(&self, name: &str) -> Option<String> {
        if let Ok(Some(v)) = self.secrets.get(name) {
            return Some(v.expose().to_string());
        }
        std::fs::read_to_string(self.telegram_file(name))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn telegram_save(&self, name: &str, value: &str) -> Result<(), WorkerError> {
        if self.secrets.set(name, &Secret::new(value)).is_ok() {
            let _ = std::fs::remove_file(self.telegram_file(name));
            return Ok(());
        }
        // no keychain (a server): an owner-only file next to the other data
        let path = self.telegram_file(name);
        let tmp = path.with_extension("tmp");
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(value.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    fn telegram_delete(&self, name: &str) {
        let _ = self.secrets.delete(name);
        let _ = std::fs::remove_file(self.telegram_file(name));
    }

    fn telegram_api_values(&self) -> Option<(i32, String)> {
        self.telegram_load(API_SECRET)
            .as_deref()
            .and_then(parse_api)
    }

    /// Saves `api_id`/`api_hash` (Ajustes). A different app keeps the
    /// session: it belongs to the account, not to the app.
    pub async fn telegram_set_api(&self, api_id: i32, api_hash: &str) -> Result<(), WorkerError> {
        let text = format!("{api_id}:{}", api_hash.trim());
        if parse_api(&text).is_none() {
            return Err(WorkerError::Other("telegram_api_invalid".into()));
        }
        self.telegram_save(API_SECRET, &text)?;
        let mut st = self.telegram.state.lock().await;
        st.client = None;
        st.login = None;
        Ok(())
    }

    pub async fn telegram_status(&self) -> TelegramStatus {
        let api = self.telegram_api_values();
        let linked = self.telegram_load(SESSION_SECRET).is_some();
        let mut account = self.telegram.state.lock().await.account.clone();
        if linked
            && account.is_none()
            && let Ok(client) = self.telegram_client().await
            && let Ok(me) = client.me().await
        {
            self.telegram.state.lock().await.account = Some(me.clone());
            account = Some(me);
        }
        TelegramStatus {
            api_configured: api.is_some(),
            api_id: api.map(|a| a.0),
            linked,
            account: if linked { account } else { None },
        }
    }

    /// The linked client (connected on first use).
    async fn telegram_client(&self) -> Result<Arc<TelegramClient>, WorkerError> {
        let api_text = self
            .telegram_load(API_SECRET)
            .ok_or_else(|| WorkerError::Other("telegram_api_invalid".into()))?;
        let (api_id, api_hash) = parse_api(&api_text)
            .ok_or_else(|| WorkerError::Other("telegram_api_invalid".into()))?;
        let session = self
            .telegram_load(SESSION_SECRET)
            .ok_or_else(|| WorkerError::Other("telegram_not_linked".into()))?;
        let mut st = self.telegram.state.lock().await;
        if let Some((text, client)) = &st.client
            && *text == api_text
        {
            return Ok(client.clone());
        }
        let client =
            Arc::new(TelegramClient::connect(api_id, &api_hash, Some(&session)).map_err(tg)?);
        st.client = Some((api_text, client.clone()));
        st.saved_session = Some(session);
        Ok(client)
    }

    /// Keeps new datacenter keys (downloads from other datacenters).
    async fn telegram_keep_session(&self, client: &TelegramClient) {
        let Some(now) = client.export_session() else {
            return;
        };
        let mut st = self.telegram.state.lock().await;
        if st.saved_session.as_deref() != Some(now.as_str())
            && self.telegram_save(SESSION_SECRET, &now).is_ok()
        {
            st.saved_session = Some(now);
        }
    }

    /// What searches and uploads read from: the test double if one is set,
    /// else the linked account.
    pub(crate) async fn telegram_api(&self) -> Result<Arc<dyn TelegramApi>, WorkerError> {
        if let Some(double) = &self.overrides.telegram {
            return Ok(double.0.clone());
        }
        let client = self.telegram_client().await?;
        Ok(client as Arc<dyn TelegramApi>)
    }

    pub async fn telegram_search(
        &self,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<TelegramSearchPage, WorkerError> {
        let cursor = match cursor.filter(|c| !c.is_empty()) {
            Some(c) => Some(
                SearchCursor::decode(c)
                    .ok_or_else(|| WorkerError::Other("invalid_cursor".into()))?,
            ),
            None => None,
        };
        let api = self.telegram_api().await?;
        let page = api.search(query, cursor.as_ref()).await.map_err(tg)?;
        if self.overrides.telegram.is_none()
            && let Ok(client) = self.telegram_client().await
        {
            self.telegram_keep_session(&client).await;
        }
        Ok(TelegramSearchPage {
            results: page.results,
            next: page.next.map(|c| c.encode()),
        })
    }

    async fn login_client(&self) -> Result<Arc<TelegramClient>, WorkerError> {
        let (api_id, api_hash) = self
            .telegram_api_values()
            .ok_or_else(|| WorkerError::Other("telegram_api_invalid".into()))?;
        Ok(Arc::new(
            TelegramClient::connect(api_id, &api_hash, None).map_err(tg)?,
        ))
    }

    async fn login_done(
        &self,
        client: &Arc<TelegramClient>,
        account: TgUser,
    ) -> Result<TelegramLogin, WorkerError> {
        let session = client
            .export_session()
            .ok_or_else(|| WorkerError::Other("telegram_error".into()))?;
        self.telegram_save(SESSION_SECRET, &session)?;
        let api_text = self.telegram_load(API_SECRET).unwrap_or_default();
        let mut st = self.telegram.state.lock().await;
        st.login = None;
        st.client = Some((api_text, client.clone()));
        st.saved_session = Some(session);
        st.account = Some(account.clone());
        Ok(TelegramLogin::Done { account })
    }

    async fn after_step(
        &self,
        client: Arc<TelegramClient>,
        step: LoginStep,
    ) -> Result<TelegramLogin, WorkerError> {
        match step {
            LoginStep::Done(user) => self.login_done(&client, user).await,
            LoginStep::Password(p) => {
                let hint = p.hint();
                self.telegram.state.lock().await.login = Some((client, Pending::Password(p)));
                Ok(TelegramLogin::Password { hint, wrong: false })
            }
            LoginStep::WrongPassword(p) => {
                let hint = p.hint();
                self.telegram.state.lock().await.login = Some((client, Pending::Password(p)));
                Ok(TelegramLogin::Password { hint, wrong: true })
            }
        }
    }

    /// Starts (or continues: call it every few seconds) the QR login.
    pub async fn telegram_login_qr(&self) -> Result<TelegramLogin, WorkerError> {
        let client = {
            let st = self.telegram.state.lock().await;
            match &st.login {
                Some((c, Pending::Qr)) => Some(c.clone()),
                _ => None,
            }
        };
        let client = match client {
            Some(c) => c,
            None => {
                let c = self.login_client().await?;
                self.telegram.state.lock().await.login = Some((c.clone(), Pending::Qr));
                c
            }
        };
        match client.qr_step().await.map_err(tg)? {
            QrStep::Show { url, expires } => {
                let svg = qr_svg(&url).unwrap_or_default();
                Ok(TelegramLogin::Qr { url, svg, expires })
            }
            QrStep::Done(user) => self.login_done(&client, user).await,
            QrStep::Password(p) => self.after_step(client, LoginStep::Password(p)).await,
        }
    }

    /// Sends the login code to `phone`.
    pub async fn telegram_login_phone(&self, phone: &str) -> Result<TelegramLogin, WorkerError> {
        let client = self.login_client().await?;
        let login = client.send_code(phone).await.map_err(tg)?;
        self.telegram.state.lock().await.login = Some((client, Pending::Phone(login)));
        Ok(TelegramLogin::Code)
    }

    pub async fn telegram_login_code(&self, code: &str) -> Result<TelegramLogin, WorkerError> {
        let pending = self.telegram.state.lock().await.login.take();
        let Some((client, Pending::Phone(login))) = pending else {
            return Err(WorkerError::Other("telegram_no_login".into()));
        };
        match client.sign_in(&login, code).await {
            Ok(step) => self.after_step(client, step).await,
            Err(e @ TgError::CodeInvalid) => {
                // the same code request stays valid: let the user retype it
                self.telegram.state.lock().await.login = Some((client, Pending::Phone(login)));
                Err(tg(e))
            }
            Err(e) => Err(tg(e)),
        }
    }

    pub async fn telegram_login_password(
        &self,
        password: &str,
    ) -> Result<TelegramLogin, WorkerError> {
        let pending = self.telegram.state.lock().await.login.take();
        let Some((client, Pending::Password(p))) = pending else {
            return Err(WorkerError::Other("telegram_no_login".into()));
        };
        let step = client.check_password(p, password).await.map_err(tg)?;
        self.after_step(client, step).await
    }

    pub async fn telegram_login_cancel(&self) {
        self.telegram.state.lock().await.login = None;
    }

    /// Unlinks: closes the session on Telegram (best effort) and forgets it.
    pub async fn telegram_logout(&self) -> Result<(), WorkerError> {
        if let Ok(client) = self.telegram_client().await {
            let _ = client.log_out().await;
        }
        self.telegram_delete(SESSION_SECRET);
        let mut st = self.telegram.state.lock().await;
        *st = State::default();
        Ok(())
    }

    /// Forgets the API values too.
    pub async fn telegram_forget_api(&self) -> Result<(), WorkerError> {
        self.telegram_logout().await?;
        self.telegram_delete(API_SECRET);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_text() {
        let hash = "0123456789abcdef0123456789ABCDEF";
        assert_eq!(
            parse_api(&format!(" 12345 : {hash} ")),
            Some((12345, hash.to_ascii_lowercase()))
        );
        assert_eq!(parse_api(&format!("0:{hash}")), None);
        assert_eq!(parse_api("12345:short"), None);
        assert_eq!(parse_api("12345"), None);
        assert_eq!(parse_api(&format!("12345:{}", "g".repeat(32))), None);
    }
}
