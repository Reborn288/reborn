//! Ajustes → Telegram: link the user's own account (QR or phone + code,
//! plus the two-step password) and search it from «Subir».

use reborn_worker::service::{LocalService, Res};
use reborn_worker::telegram::{TelegramLogin, TelegramSearchPage, TelegramStatus};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn tg_status(app: State<'_, Arc<LocalService>>) -> Res<TelegramStatus> {
    app.telegram_status().await
}

#[tauri::command]
pub async fn tg_set_api(
    app: State<'_, Arc<LocalService>>,
    api_id: i32,
    api_hash: String,
) -> Res<()> {
    app.telegram_set_api(api_id, api_hash).await
}

#[tauri::command]
pub async fn tg_forget(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.telegram_forget().await
}

#[tauri::command]
pub async fn tg_login_qr(app: State<'_, Arc<LocalService>>) -> Res<TelegramLogin> {
    app.telegram_login_qr().await
}

#[tauri::command]
pub async fn tg_login_phone(
    app: State<'_, Arc<LocalService>>,
    phone: String,
) -> Res<TelegramLogin> {
    app.telegram_login_phone(phone).await
}

#[tauri::command]
pub async fn tg_login_code(app: State<'_, Arc<LocalService>>, code: String) -> Res<TelegramLogin> {
    app.telegram_login_code(code).await
}

#[tauri::command]
pub async fn tg_login_password(
    app: State<'_, Arc<LocalService>>,
    password: String,
) -> Res<TelegramLogin> {
    app.telegram_login_password(password).await
}

#[tauri::command]
pub async fn tg_login_cancel(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.telegram_login_cancel().await
}

#[tauri::command]
pub async fn tg_logout(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.telegram_logout().await
}

#[tauri::command]
pub async fn tg_search(
    app: State<'_, Arc<LocalService>>,
    query: String,
    cursor: Option<String>,
) -> Res<TelegramSearchPage> {
    app.telegram_search(query, cursor).await
}
