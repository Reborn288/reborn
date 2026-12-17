//! Tauri commands of the «Renombrador multimedia» tab. The renamer itself
//! lives in `reborn-renamer`, shared with the web interface and the CLI.

pub use reborn_renamer::mediainfo;

pub mod commands {
    use reborn_renamer::history::HistoryEntry;
    use reborn_renamer::providers::{Candidate, MediaKind};
    use reborn_renamer::service::WithReport;
    use reborn_renamer::session::{ManualDetails, Options, ScanMode};
    pub use reborn_renamer::{RenamerState, Snapshot};
    use tauri::State;

    type Res<T> = Result<T, String>;

    #[tauri::command]
    pub async fn mr_state(st: State<'_, RenamerState>, scope: Option<String>) -> Res<Snapshot> {
        st.state(scope).await
    }

    #[tauri::command]
    pub async fn mr_scan(
        st: State<'_, RenamerState>,
        paths: Vec<String>,
        mode: ScanMode,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.scan(paths, mode, scope).await
    }

    #[tauri::command]
    pub async fn mr_clear(st: State<'_, RenamerState>, scope: Option<String>) -> Res<Snapshot> {
        st.clear(scope).await
    }

    #[tauri::command]
    pub async fn mr_remove(
        st: State<'_, RenamerState>,
        ids: Vec<u32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.remove(ids, scope).await
    }

    #[tauri::command]
    pub async fn mr_identify(
        st: State<'_, RenamerState>,
        ids: Vec<u32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.identify(ids, scope).await
    }

    #[tauri::command]
    pub async fn mr_search(
        st: State<'_, RenamerState>,
        id: u32,
        kind: MediaKind,
        query: String,
        year: Option<i32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.search(id, kind, query, year, scope).await
    }

    #[tauri::command]
    pub async fn mr_choose(
        st: State<'_, RenamerState>,
        ids: Vec<u32>,
        candidate: Candidate,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.choose(ids, candidate, scope).await
    }

    #[tauri::command]
    pub async fn mr_set_episode(
        st: State<'_, RenamerState>,
        id: u32,
        season: i32,
        episodes: Vec<i32>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.set_episode(id, season, episodes, scope).await
    }

    /// Hand-set audio languages of an item (empty: back to the detected ones).
    #[tauri::command]
    pub async fn mr_set_languages(
        st: State<'_, RenamerState>,
        id: u32,
        languages: Vec<String>,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.set_languages(id, languages, scope).await
    }

    #[tauri::command]
    pub async fn up_set_languages(
        st: State<'_, RenamerState>,
        ids: Vec<u32>,
        languages: Vec<String>,
        replace: bool,
    ) -> Res<Snapshot> {
        st.set_upload_languages(ids, languages, replace).await
    }

    /// Technical data of an item typed in by hand (resolution, video codec,
    /// HDR, audio tracks).
    #[tauri::command]
    pub async fn mr_set_details(
        st: State<'_, RenamerState>,
        id: u32,
        details: ManualDetails,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.set_details(id, details, scope).await
    }

    #[tauri::command]
    pub async fn mr_set_kind(
        st: State<'_, RenamerState>,
        id: u32,
        kind: MediaKind,
        scope: Option<String>,
    ) -> Res<Snapshot> {
        st.set_kind(id, kind, scope).await
    }

    #[tauri::command]
    pub async fn mr_set_options(st: State<'_, RenamerState>, options: Options) -> Res<Snapshot> {
        st.set_options(options).await
    }

    #[tauri::command]
    pub async fn mr_rename(st: State<'_, RenamerState>, ids: Vec<u32>) -> Res<WithReport> {
        st.rename(ids).await
    }

    #[tauri::command]
    pub async fn mr_undo(st: State<'_, RenamerState>) -> Res<WithReport> {
        st.undo().await
    }

    /// Recent persistent rename/undo history entries (newest first).
    #[tauri::command]
    pub async fn mr_history(
        st: State<'_, RenamerState>,
        limit: Option<usize>,
    ) -> Res<Vec<HistoryEntry>> {
        st.history(limit).await
    }

    /// Stores or clears (empty value) one of the renamer's keys. Write-only.
    #[tauri::command]
    pub async fn mr_set_key(
        st: State<'_, RenamerState>,
        kind: String,
        value: String,
    ) -> Res<Snapshot> {
        st.set_key(kind, value).await
    }
}
