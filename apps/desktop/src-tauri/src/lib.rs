//! Desktop shell: exposes the worker runtime to the UI as Tauri commands.
//!
//! The app only collaborates with a coordinator: the user configures where
//! content comes from (AllDebrid or a Usenet account), where it is published
//! (a Usenet account) and an uploader token; the worker then runs on its own.
//!
//! Security notes:
//! * Secrets flow UI → backend only (when the user types them). No command
//!   returns a secret; the UI only learns whether one is configured.
//! * The coordinator cannot reach this process except through the worker's
//!   own pull loop (no inbound ports, no remote commands).
//! * Capabilities restrict the webview to these commands.

mod catalog;
mod media_renamer;
mod preview;
mod requests;
mod telegram;
mod turbo;
mod upload;
mod upload_addons;
mod upload_links;

use reborn_worker::service::{LocalService, Overview, Res};
use reborn_worker::{AfterAction, AfterPlan, ScheduledStop, WorkerConfig};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;

#[tauri::command]
async fn overview(app: State<'_, Arc<LocalService>>) -> Res<Overview> {
    app.overview().await
}

/// Collaborators, ranking and catalog progress. `None` when not joined to a
/// coordinator or when the coordinator is older. The nick is shared first
/// if the coordinator does not have it yet.
#[tauri::command]
async fn network_community(
    app: State<'_, Arc<LocalService>>,
) -> Res<Option<reborn_protocol::CommunityOverview>> {
    app.network_community().await
}

#[tauri::command]
async fn get_config(app: State<'_, Arc<LocalService>>) -> Res<WorkerConfig> {
    app.get_config().await
}

/// Saves the configuration. With `restart`, the worker is restarted so it
/// uses new accounts right away (it only reads them when it starts).
#[tauri::command]
async fn save_config(
    app: State<'_, Arc<LocalService>>,
    config: WorkerConfig,
    restart: Option<bool>,
) -> Res<()> {
    app.save_config(config, restart).await
}

/// Stores a secret typed by the user. `kind`: "alldebrid" | "usenet" | "proxy".
#[tauri::command]
async fn set_secret(
    app: State<'_, Arc<LocalService>>,
    kind: String,
    profile: Option<String>,
    value: String,
) -> Res<()> {
    app.set_secret(kind, profile, value).await
}

#[tauri::command]
async fn check_network_proxy(
    app: State<'_, Arc<LocalService>>,
    provider: String,
) -> Res<reborn_worker::ProxyCheck> {
    app.check_network_proxy(provider).await
}

#[tauri::command]
async fn check_alldebrid(app: State<'_, Arc<LocalService>>) -> Res<serde_json::Value> {
    app.check_alldebrid().await
}

/// Checks a Usenet account: the one named `profile`, or the main one of
/// `role`: "destination" (default) or "source".
#[tauri::command]
async fn check_usenet(
    app: State<'_, Arc<LocalService>>,
    role: Option<String>,
    profile: Option<String>,
) -> Res<reborn_nntp::ConnectionCheck> {
    app.check_usenet(role, profile).await
}

#[tauri::command]
async fn set_manual_pause(app: State<'_, Arc<LocalService>>, paused: bool) -> Res<()> {
    app.set_manual_pause(paused).await
}

#[tauri::command]
async fn set_after_current(
    app: State<'_, Arc<LocalService>>,
    action: Option<AfterAction>,
) -> Res<()> {
    app.set_after_current(action).await
}

#[tauri::command]
async fn set_upload_after(app: State<'_, Arc<LocalService>>, plan: Option<AfterPlan>) -> Res<()> {
    app.set_upload_after(plan).await
}

#[tauri::command]
async fn set_scheduled_stop(
    app: State<'_, Arc<LocalService>>,
    stop: Option<ScheduledStop>,
) -> Res<()> {
    app.set_scheduled_stop(stop).await
}

#[tauri::command]
async fn cancel_poweroff(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.cancel_poweroff().await
}

#[tauri::command]
async fn poweroff_now(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.poweroff_now().await
}

#[tauri::command]
async fn dismiss_after_notice(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.dismiss_after_notice().await
}

#[tauri::command]
async fn reset_upload_cap(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.reset_upload_cap().await
}

/// Joins the coordinator with an uploader token and starts working.
#[tauri::command]
async fn coordinator_join(
    app: State<'_, Arc<LocalService>>,
    url: String,
    token: String,
    name: String,
    consent: bool,
) -> Res<String> {
    app.coordinator_join(url, token, name, consent).await
}

#[tauri::command]
async fn coordinator_set_url(app: State<'_, Arc<LocalService>>, url: String) -> Res<()> {
    app.coordinator_set_url(url).await
}

#[tauri::command]
async fn coordinator_leave(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.coordinator_leave().await
}

#[tauri::command]
async fn worker_start(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.worker_start().await
}

#[tauri::command]
async fn worker_stop(app: State<'_, Arc<LocalService>>) -> Res<()> {
    app.worker_stop().await
}

#[tauri::command]
async fn update_status(app: State<'_, Arc<LocalService>>) -> Res<reborn_updater::UpdateStatus> {
    app.update_status().await
}

#[tauri::command]
async fn update_check(app: State<'_, Arc<LocalService>>) -> Res<reborn_updater::UpdateStatus> {
    app.update_check().await
}

#[tauri::command]
async fn update_apply(app: State<'_, Arc<LocalService>>) -> Res<reborn_updater::UpdateStatus> {
    app.update_apply().await
}

/// System notification when the AllDebrid account turns out to be suspended or
/// without premium: the window is usually closed, with the worker running in
/// the tray.
async fn notify_account(app: tauri::AppHandle, service: Arc<LocalService>, english: bool) {
    let mut told = None;
    loop {
        let problem = if service.account_suspended().await {
            Some(if english {
                "AllDebrid account suspended. Open the app and change the key."
            } else {
                "Cuenta de AllDebrid suspendida. Abre la app y cambia la clave."
            })
        } else if service.stopped_without_premium().await {
            Some(if english {
                "AllDebrid says your account is not premium: expired or suspended. Open the app."
            } else {
                "AllDebrid dice que tu cuenta no es premium: caducada o suspendida. Abre la app."
            })
        } else {
            None
        };
        if let Some(body) = problem
            && told != problem
        {
            let title = if english {
                "Reborn has stopped"
            } else {
                "Reborn se ha detenido"
            };
            if let Err(e) = app.notification().builder().title(title).body(body).show() {
                tracing::warn!(error = %e, "could not show the notification");
            }
        }
        told = problem;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

/// The countdown to power off must be seen even with the window closed.
async fn announce_poweroff(app: AppHandle, state: Arc<LocalService>, english: bool) {
    let mut announced = false;
    loop {
        let counting = state.poweroff_at().is_some();
        if counting && !announced {
            show_window(&app);
            let (title, body) = if english {
                (
                    "The computer is about to shut down",
                    "Open Reborn to cancel it.",
                )
            } else {
                ("El PC se va a apagar", "Abre Reborn para cancelarlo.")
            };
            if let Err(e) = app.notification().builder().title(title).body(body).show() {
                tracing::warn!(error = %e, "could not show the notification");
            }
        }
        announced = counting;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("REBORN_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .try_init();
    let state = match LocalService::new() {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("cannot start: {e}");
            std::process::exit(1);
        }
    };
    let renamer = media_renamer::commands::RenamerState::new(
        state.secrets(),
        state.data_dir().join("renamer-history.jsonl"),
    );
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_window(app)
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(Arc::clone(&state))
        .manage(upload::DirectDownload::default())
        .manage(reborn_renamer::addons::AddonState::default())
        .manage(reborn_renamer::links::LinksState::default())
        .manage(reborn_renamer::preview::PreviewServer::default())
        .manage(renamer)
        .setup(move |app| {
            app.state::<media_renamer::commands::RenamerState>()
                .clean_copies(state.copies());
            // the renamer's bundled libmediainfo (absent in dev builds)
            if let Ok(dir) = app.path().resource_dir() {
                media_renamer::mediainfo::ffi::set_bundled_dir(dir.join("mediainfo"));
            }
            let english = tauri::async_runtime::block_on(state.get_config())?.language == "en";
            let label = |es: &'static str, en: &'static str| if english { en } else { es };
            let show = MenuItem::with_id(
                app,
                "show",
                label("Abrir reborn", "Open reborn"),
                true,
                None::<&str>,
            )?;
            let pause =
                MenuItem::with_id(app, "pause", label("Pausar", "Pause"), true, None::<&str>)?;
            let resume = MenuItem::with_id(
                app,
                "resume",
                label("Reanudar", "Resume"),
                true,
                None::<&str>,
            )?;
            let after_pause = MenuItem::with_id(
                app,
                "after_pause",
                label("Pausar al terminar", "Pause after upload"),
                true,
                None::<&str>,
            )?;
            let after_poweroff = MenuItem::with_id(
                app,
                "after_poweroff",
                label("Apagar al terminar", "Shut down after upload"),
                true,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", label("Salir", "Quit"), true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&show, &pause, &after_pause, &after_poweroff, &resume, &quit],
            )?;
            let tray_state = Arc::clone(&state);
            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("reborn")
                .on_menu_event(move |app, e| match e.id.as_ref() {
                    "show" => show_window(app),
                    "pause" | "resume" => {
                        let paused = e.id.as_ref() == "pause";
                        let s = Arc::clone(&tray_state);
                        tauri::async_runtime::spawn(async move {
                            let _ = s.set_manual_pause(paused).await;
                        });
                    }
                    "after_pause" | "after_poweroff" => {
                        let action = if e.id.as_ref() == "after_poweroff" {
                            AfterAction::Poweroff
                        } else {
                            AfterAction::Pause
                        };
                        // The window shows what was chosen, how to cancel it
                        // and, with nothing in progress, that it did nothing.
                        let (s, app) = (Arc::clone(&tray_state), app.clone());
                        tauri::async_runtime::spawn(async move {
                            if s.uploading_for_coordinator().await {
                                let _ = s.set_after_current(Some(action)).await;
                            }
                            show_window(&app);
                        });
                    }
                    "quit" => {
                        let (s, app) = (Arc::clone(&tray_state), app.clone());
                        tauri::async_runtime::spawn(async move {
                            s.give_back_copy().await;
                            app.exit(0);
                        });
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            tauri::async_runtime::spawn(notify_account(
                app.handle().clone(),
                Arc::clone(&state),
                english,
            ));
            tauri::async_runtime::spawn(announce_poweroff(
                app.handle().clone(),
                Arc::clone(&state),
                english,
            ));
            // Everything configured: start working right away.
            let s = Arc::clone(&state);
            tauri::async_runtime::spawn(async move {
                if let Err(e) = s.auto_start().await {
                    tracing::warn!(error = %e, "worker did not start");
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the worker running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            overview,
            network_community,
            get_config,
            save_config,
            set_secret,
            check_network_proxy,
            check_alldebrid,
            check_usenet,
            set_manual_pause,
            set_after_current,
            set_upload_after,
            set_scheduled_stop,
            cancel_poweroff,
            poweroff_now,
            dismiss_after_notice,
            reset_upload_cap,
            coordinator_join,
            coordinator_set_url,
            coordinator_leave,
            worker_start,
            worker_stop,
            update_status,
            update_check,
            update_apply,
            media_renamer::commands::mr_state,
            media_renamer::commands::mr_scan,
            media_renamer::commands::mr_clear,
            media_renamer::commands::mr_remove,
            media_renamer::commands::mr_identify,
            media_renamer::commands::mr_search,
            media_renamer::commands::mr_choose,
            media_renamer::commands::mr_set_episode,
            media_renamer::commands::mr_set_kind,
            media_renamer::commands::mr_set_languages,
            media_renamer::commands::mr_set_details,
            media_renamer::commands::up_set_languages,
            media_renamer::commands::mr_set_options,
            media_renamer::commands::mr_rename,
            media_renamer::commands::mr_undo,
            media_renamer::commands::mr_history,
            media_renamer::commands::mr_set_key,
            upload::up_start,
            upload::up_list,
            upload::up_catalog_versions,
            upload::up_publication_status,
            upload::up_retry_publication,
            upload::up_pause,
            upload::up_cancel,
            upload::up_dismiss,
            upload::up_fresh,
            upload::up_add_link,
            upload::up_add_addon_stream,
            upload_links::lk_search,
            upload_links::lk_title,
            upload_links::lk_poster,
            upload_links::lk_versions,
            upload_links::lk_check,
            upload_links::lk_send,
            upload_links::lk_direct,
            upload_links::lk_magnets,
            upload_links::lk_nebula,
            upload_links::lk_nebula_update,
            upload_links::lk_nebula_resolved,
            upload_addons::up_addon_connect,
            upload_addons::up_addon_list,
            upload_addons::up_addon_open,
            upload_addons::up_addon_remove,
            upload_addons::up_addon_catalog,
            upload_addons::up_addon_poster,
            upload_addons::up_addon_episodes,
            upload_addons::up_addon_streams,
            upload::up_cancel_direct_download,
            upload::up_add_nzb,
            upload::up_add_archives,
            upload::up_add_telegram,
            preview::up_preview,
            preview::catalog_preview,
            catalog::catalog_browse,
            catalog::catalog_facets,
            catalog::catalog_title_versions,
            catalog::catalog_download_nzb,
            telegram::tg_status,
            telegram::tg_set_api,
            telegram::tg_forget,
            telegram::tg_login_qr,
            telegram::tg_login_phone,
            telegram::tg_login_code,
            telegram::tg_login_password,
            telegram::tg_login_cancel,
            telegram::tg_logout,
            telegram::tg_search,
            upload::up_nzb,
            requests::rq_me,
            requests::rq_list,
            requests::rq_set_status,
            requests::rq_titles,
            requests::rq_title,
            requests::rq_episodes,
            requests::rq_set_status_many,
            requests::rq_catalog,
            requests::rq_reports,
            requests::rq_report,
            requests::rq_report_vote,
            requests::rq_report_status,
            turbo::turbo_status,
            turbo::turbo_set
        ])
        .build(tauri::generate_context!())
        .expect("error while running reborn")
        .run(|_, event| {
            // The process ends without dropping the service.
            if let tauri::RunEvent::Exit = event {
                reborn_worker::flush_checkpoints();
            }
        });
}
