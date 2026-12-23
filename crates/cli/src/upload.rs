//! `reborn upload` and `reborn telegram`: «Subir» without a graphical
//! interface (over SSH, in scripts). One command adds the inputs, identifies
//! them with TMDB/TheTVDB, shows what will be published and uploads the
//! ready items, waiting until they finish; the same code as the desktop app
//! and the web interface (`reborn_renamer`).

use clap::{Args, Subcommand, ValueEnum};
use reborn_provider_telegram::{TgFileRef, TgFound};
use reborn_renamer::RenamerState;
use reborn_renamer::session::{ItemView, ScanMode, Status};
use reborn_renamer::upload::{self, AddReport, DirectDownload, LinkRequest};
use reborn_worker::local_upload::LocalUploadState;
use reborn_worker::service::LocalService;
use reborn_worker::telegram::TelegramLogin;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const SCOPE: Option<&str> = Some("upload");

#[derive(Args, Debug, Default)]
pub struct UploadArgs {
    /// Files or folders on this computer, `.nzb` files, or direct/AllDebrid links.
    pub inputs: Vec<String>,
    /// Search your linked Telegram account and upload the results chosen with --pick.
    #[arg(long, value_name = "TEXT")]
    pub telegram: Option<String>,
    /// Telegram results to upload, by the number shown in the list (e.g. 1,3).
    #[arg(long, value_delimiter = ',', requires = "telegram")]
    pub pick: Vec<usize>,
    /// What the inputs are: auto (default), movies or tv.
    #[arg(long, value_enum, default_value = "auto")]
    pub mode: ModeArg,
    /// Force the match of the only item, e.g. `tmdb:603`, `tvdb:81189` or an IMDb id.
    #[arg(long = "match", value_name = "ID")]
    pub matched: Option<String>,
    /// Season of the only item (with --episode).
    #[arg(long, requires = "episode")]
    pub season: Option<i32>,
    /// Episode(s) of the only item, e.g. 3 or 3,4.
    #[arg(long, value_delimiter = ',', requires = "season")]
    pub episode: Vec<i32>,
    /// Audio language(s) for items where none was detected, e.g. spa or spa,eng.
    #[arg(long, value_delimiter = ',')]
    pub language: Vec<String>,
    /// Links are from a direct server, not AllDebrid.
    #[arg(long)]
    pub direct: bool,
    /// Upload account (default: every upload account).
    #[arg(long)]
    pub account: Option<String>,
    /// File with the password of encrypted archives.
    #[arg(long)]
    pub archive_password_file: Option<PathBuf>,
    /// Folder where the NZBs are written (default: the configured output folder).
    #[arg(long)]
    pub nzb_dir: Option<PathBuf>,
    /// Only add and identify: show what would be uploaded.
    #[arg(long)]
    pub dry_run: bool,
}

/// `--mode` (clap needs its own type with a default).
#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum ModeArg {
    #[default]
    Auto,
    Movies,
    Tv,
}

impl From<ModeArg> for ScanMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Auto => ScanMode::Auto,
            ModeArg::Movies => ScanMode::Movies,
            ModeArg::Tv => ScanMode::Tv,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum TelegramCmd {
    /// Show whether a Telegram account is linked.
    Status,
    /// Save your Telegram app values (from https://my.telegram.org/apps).
    SetApi {
        api_id: i32,
        /// File with the api_hash (default: asked, hidden).
        #[arg(long)]
        api_hash_file: Option<PathBuf>,
    },
    /// Link your Telegram account: a QR code in the terminal, or --phone.
    Login {
        /// Phone number with country prefix (e.g. +34600000000) instead of the QR code.
        #[arg(long)]
        phone: Option<String>,
    },
    /// Unlink (also closes the session in Telegram).
    Logout,
    /// Search your chats, groups and channels.
    Search { text: String },
}

/// Where the user sees what happens; a trait so tests can capture it.
pub trait Out {
    fn line(&mut self, s: &str);
    fn progress(&mut self, s: &str) {
        self.line(s)
    }
}

pub struct Stdout;
impl Out for Stdout {
    fn line(&mut self, s: &str) {
        println!("{s}");
    }
    fn progress(&mut self, s: &str) {
        print!("\r{s}\x1b[K");
        let _ = std::io::stdout().flush();
    }
}

fn is_link(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://") || l.starts_with("magnet:")
}

fn is_nzb(s: &str) -> bool {
    s.to_ascii_lowercase().ends_with(".nzb")
}

fn absolute(p: &str) -> Result<String, String> {
    let path = Path::new(p);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let abs = std::fs::canonicalize(&abs).map_err(|_| format!("not found: {p}"))?;
    Ok(abs.to_string_lossy().into_owned())
}

fn report_line(out: &mut dyn Out, what: &str, r: &AddReport) {
    let mut s = format!("{what}: {} added", r.added);
    if r.archives > 0 {
        s.push_str(&format!(", {} archive(s) left out", r.archives));
    }
    if r.locked > 0 {
        s.push_str(&format!(
            ", {} encrypted archive(s) need --archive-password-file",
            r.locked
        ));
    }
    if !r.skipped.is_empty() {
        s.push_str(&format!(", not video: {}", r.skipped.join(", ")));
    }
    if !r.incomplete.is_empty() {
        s.push_str(&format!(", incomplete: {}", r.incomplete.join(", ")));
    }
    out.line(&s);
}

/// Telegram search results, numbered from 1 across pages, until `want` or the end.
async fn telegram_results(
    app: &LocalService,
    query: &str,
    want: usize,
) -> Result<Vec<TgFound>, String> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page = app.telegram_search(query.to_string(), cursor).await?;
        all.extend(page.results);
        cursor = page.next;
        if cursor.is_none() || all.len() >= want {
            return Ok(all);
        }
    }
}

fn print_found(out: &mut dyn Out, found: &[TgFound]) {
    for (i, f) in found.iter().enumerate() {
        out.line(&format!(
            "{:>3}  {}  ({}, {})",
            i + 1,
            f.file.name,
            human(f.file.size),
            f.chat
        ));
    }
}

pub fn human(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn match_text(it: &ItemView) -> String {
    match &it.chosen {
        Some(c) => {
            let id = if !c.tmdb_id.is_empty() {
                format!("tmdb:{}", c.tmdb_id)
            } else {
                format!("tvdb:{}", c.tvdb_id)
            };
            let mut s = format!("{} ({}) {id}", c.title, c.year);
            if it.season >= 0 && !it.episodes.is_empty() {
                let eps: Vec<String> = it.episodes.iter().map(|e| format!("E{e:02}")).collect();
                s.push_str(&format!(" S{:02}{}", it.season, eps.join("")));
            }
            s
        }
        None if !it.candidates.is_empty() => format!(
            "choose with --match: {}",
            it.candidates
                .iter()
                .take(3)
                .map(|c| {
                    let id = if c.tmdb_id.is_empty() {
                        format!("tvdb:{}", c.tvdb_id)
                    } else {
                        format!("tmdb:{}", c.tmdb_id)
                    };
                    format!("{id} {} ({})", c.title, c.year)
                })
                .collect::<Vec<_>>()
                .join(" | ")
        ),
        None => "no match".into(),
    }
}

fn status_text(it: &ItemView) -> String {
    let s = match it.status {
        Status::Ready => "ready",
        Status::NeedsChoice => "needs a match",
        Status::Unidentified => "not identified",
        Status::Conflict => "conflict",
        Status::Error => "error",
        Status::Unchanged => "unchanged",
        Status::Renamed => "renamed",
    };
    match &it.problem {
        Some(p) => format!("{s} ({p})"),
        None => s.into(),
    }
}

fn print_items(out: &mut dyn Out, items: &[ItemView]) {
    for it in items {
        let origin = it.origin.as_deref().unwrap_or("disk");
        out.line(&format!(
            "#{:<3} [{}] {} — {} — {}",
            it.id,
            origin,
            it.original,
            match_text(it),
            status_text(it)
        ));
        if let Some(p) = &it.proposed {
            out.line(&format!("      → {p}"));
        }
        if it.problem.as_deref() == Some("no_language") {
            out.line("      no audio language detected: add --language spa (or eng, …)");
        }
    }
}

/// Runs `reborn upload` against `app`. Returns an error if nothing could be
/// uploaded or any upload failed.
pub async fn run_upload(
    app: &Arc<LocalService>,
    renamer: &RenamerState,
    args: UploadArgs,
    out: &mut dyn Out,
) -> Result<(), String> {
    if args.inputs.is_empty() && args.telegram.is_none() {
        return Err(
            "nothing to upload: give files, folders, links, .nzb files or --telegram".into(),
        );
    }
    let mode: ScanMode = args.mode.into();
    let password = match &args.archive_password_file {
        Some(p) => Some(
            std::fs::read_to_string(p)
                .map_err(|e| format!("cannot read the archive password file: {e}"))?
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        ),
        None => None,
    };
    let download = DirectDownload::default();

    // Telegram: list, or add the picked results
    if let Some(query) = &args.telegram {
        let want = args.pick.iter().copied().max().unwrap_or(20).max(1);
        let found = telegram_results(app, query, want).await?;
        if args.pick.is_empty() {
            if found.is_empty() {
                out.line("Telegram: nothing found");
            } else {
                print_found(out, &found);
                out.line("Upload with --pick, e.g. --pick 1,3");
            }
            if args.inputs.is_empty() {
                return Ok(());
            }
        } else {
            let mut files: Vec<TgFileRef> = Vec::new();
            for n in &args.pick {
                let f = found
                    .get(n.wrapping_sub(1))
                    .ok_or_else(|| format!("--pick {n}: there are {} results", found.len()))?;
                files.push(f.file.clone());
            }
            let r = upload::add_telegram(app, renamer, files, mode, password.clone()).await?;
            report_line(out, "Telegram", &r);
        }
    }

    // links, NZBs and paths, in that order
    let links: Vec<&String> = args.inputs.iter().filter(|s| is_link(s)).collect();
    if !links.is_empty() {
        let req = LinkRequest {
            link: links
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            mode,
            password: password.clone(),
            direct: Some(args.direct),
            allow_download: None,
        };
        let r = upload::add_link(app, renamer, &download, req, None).await?;
        report_line(out, "links", &r);
    }
    let mut nzbs = Vec::new();
    let mut paths = Vec::new();
    for s in args.inputs.iter().filter(|s| !is_link(s)) {
        let abs = absolute(s)?;
        if is_nzb(&abs) && Path::new(&abs).is_file() {
            nzbs.push(abs);
        } else {
            paths.push(abs);
        }
    }
    if !nzbs.is_empty() {
        let r = upload::add_nzb(app, renamer, nzbs, mode).await?;
        report_line(out, "NZB", &r);
    }
    if !paths.is_empty() {
        let before = renamer.state(scope()).await?.items.len();
        let s = renamer.scan(paths.clone(), mode, scope()).await?;
        let found = s.items.len() - before;
        let r = upload::add_archives(app, renamer, paths, mode, password).await?;
        out.line(&format!("files: {found} added"));
        if r.added > 0 || r.archives > 0 || r.locked > 0 {
            report_line(out, "archives", &r);
        }
    }

    let mut state = renamer.state(scope()).await?;
    if state.items.is_empty() {
        return Err("no videos to upload".into());
    }
    let pending: Vec<u32> = state
        .items
        .iter()
        .filter(|i| i.chosen.is_none())
        .map(|i| i.id)
        .collect();
    if !pending.is_empty() && (state.keys.tmdb || state.keys.tvdb) {
        state = renamer.identify(pending, scope()).await?;
    }

    // a match or an episode for the only item
    if args.matched.is_some() || args.season.is_some() {
        let [only] = state.items.as_slice() else {
            return Err("--match, --season and --episode need exactly one item".into());
        };
        let id = only.id;
        let kind = only.kind;
        if let Some(m) = &args.matched {
            let s = renamer.search(id, kind, m.clone(), None, scope()).await?;
            let item = s.items.iter().find(|i| i.id == id).ok_or("item gone")?;
            let candidate = item
                .candidates
                .first()
                .cloned()
                .ok_or_else(|| format!("--match {m}: nothing found"))?;
            state = renamer.choose(vec![id], candidate, scope()).await?;
        }
        if let Some(season) = args.season {
            state = renamer
                .set_episode(id, season, args.episode.clone(), scope())
                .await?;
        }
    }

    if !args.language.is_empty() {
        let missing: Vec<u32> = state
            .items
            .iter()
            .filter(|i| i.problem.as_deref() == Some("no_language"))
            .map(|i| i.id)
            .collect();
        for id in missing {
            state = renamer
                .set_languages(id, args.language.clone(), scope())
                .await?;
        }
    }

    print_items(out, &state.items);
    if !state.keys.tmdb && !state.keys.tvdb {
        out.line("No TMDB/TheTVDB key: set one in the desktop app or the web interface.");
    }
    let ready: Vec<u32> = state
        .items
        .iter()
        .filter(|i| i.status == Status::Ready)
        .map(|i| i.id)
        .collect();
    if args.dry_run {
        out.line(&format!(
            "{} of {} ready (dry run: nothing uploaded)",
            ready.len(),
            state.items.len()
        ));
        return Ok(());
    }
    if ready.is_empty() {
        return Err("nothing is ready to upload (see the list above)".into());
    }

    let before: HashSet<String> = app.local_uploads().into_iter().map(|u| u.id).collect();
    let started = upload::start(app, renamer, ready, args.account.clone()).await?;
    for (id, problem) in &started.failed {
        out.line(&format!("#{id} not queued: {problem}"));
    }
    let ours: Vec<String> = app
        .local_uploads()
        .into_iter()
        .map(|u| u.id)
        .filter(|id| !before.contains(id))
        .collect();
    if ours.is_empty() {
        return Err("no upload was queued".into());
    }
    out.line(&format!("uploading {} item(s)…", ours.len()));
    wait(app, &ours, out).await?;

    let nzb_dir = match args.nzb_dir {
        Some(d) => Some(d),
        None => app.get_config().await.ok().and_then(|c| c.output_dir),
    };
    let mut failed = 0;
    for u in app
        .local_uploads()
        .into_iter()
        .filter(|u| ours.contains(&u.id))
    {
        match u.state {
            LocalUploadState::Done | LocalUploadState::Duplicate => {
                let mut line = format!("done: {}", u.title);
                if let Some(nzb) = app.local_upload_nzb(&u.id) {
                    let dir = nzb_dir.clone().unwrap_or_else(|| PathBuf::from("."));
                    let path = dir.join(safe_name(&u.title));
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    std::fs::write(&path, nzb).map_err(|e| e.to_string())?;
                    line.push_str(&format!(" — NZB: {}", path.display()));
                }
                if let Some(m) = &u.manifest_path {
                    line.push_str(&format!(" — manifest: {m}"));
                }
                out.line(&line);
            }
            _ => {
                failed += 1;
                out.line(&format!(
                    "failed: {} — {}",
                    u.title,
                    u.error.as_deref().unwrap_or("?")
                ));
            }
        }
    }
    if failed > 0 || !started.failed.is_empty() {
        return Err(format!(
            "{} upload(s) did not finish",
            failed + started.failed.len()
        ));
    }
    Ok(())
}

fn scope() -> Option<String> {
    SCOPE.map(str::to_string)
}

fn safe_name(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .take(150)
        .collect();
    let clean = clean.trim_matches(['.', ' ']);
    format!("{}.nzb", if clean.is_empty() { "subida" } else { clean })
}

/// Waits for the uploads `ids` to end, showing progress.
async fn wait(app: &LocalService, ids: &[String], out: &mut dyn Out) -> Result<(), String> {
    loop {
        let views: Vec<_> = app
            .local_uploads()
            .into_iter()
            .filter(|u| ids.contains(&u.id))
            .collect();
        let running = views.iter().any(|u| {
            matches!(
                u.state,
                LocalUploadState::Queued | LocalUploadState::Running
            )
        });
        let total: u64 = views.iter().map(|u| u.total_bytes.max(1)).sum();
        let done: u64 = views
            .iter()
            .map(|u| {
                if matches!(
                    u.state,
                    LocalUploadState::Queued | LocalUploadState::Running
                ) {
                    u.progress.bytes_confirmed.min(u.total_bytes)
                } else {
                    u.total_bytes.max(1)
                }
            })
            .sum();
        out.progress(&format!(
            "{:>3}%  {} / {}",
            done * 100 / total.max(1),
            human(done),
            human(total)
        ));
        if !running {
            out.line("");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn read_line(label: &str) -> Result<String, String> {
    print!("{label}: ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    std::io::stdin()
        .read_line(&mut s)
        .map_err(|e| format!("cannot read input: {e}"))?;
    Ok(s.trim().to_string())
}

/// `reborn telegram …`.
pub async fn run_telegram(app: &LocalService, cmd: TelegramCmd) -> Result<(), String> {
    match cmd {
        TelegramCmd::Status => {
            let s = app.telegram_status().await?;
            if !s.api_configured {
                println!("No Telegram app values: run `reborn telegram set-api <api_id>`.");
            } else if let Some(a) = s.account.filter(|_| s.linked) {
                match a.username {
                    Some(u) => println!("Linked as {} (@{u})", a.name),
                    None => println!("Linked as {}", a.name),
                }
            } else {
                println!("Not linked: run `reborn telegram login`.");
            }
        }
        TelegramCmd::SetApi {
            api_id,
            api_hash_file,
        } => {
            let hash = match api_hash_file {
                Some(p) => std::fs::read_to_string(p)
                    .map_err(|e| format!("cannot read the api_hash file: {e}"))?
                    .trim()
                    .to_string(),
                None => crate::prompt_secret("api_hash")?.expose().to_string(),
            };
            app.telegram_set_api(api_id, hash).await?;
            println!("Saved. Now run `reborn telegram login`.");
        }
        TelegramCmd::Login { phone } => {
            let mut step = match phone {
                Some(p) => app.telegram_login_phone(p).await?,
                None => app.telegram_login_qr().await?,
            };
            let mut shown = String::new();
            loop {
                step = match step {
                    TelegramLogin::Qr { url, .. } => {
                        if url != shown {
                            if let Some(qr) = reborn_provider_telegram::qr_text(&url) {
                                println!("{qr}");
                            } else {
                                println!("Open this link on a device with Telegram: {url}");
                            }
                            println!(
                                "On your phone: Telegram → Settings → Devices → Link Desktop Device, and scan it."
                            );
                            shown = url;
                        }
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        app.telegram_login_qr().await?
                    }
                    TelegramLogin::Code => {
                        let code = read_line("Code sent by Telegram")?;
                        app.telegram_login_code(code).await?
                    }
                    TelegramLogin::Password { hint, wrong } => {
                        if wrong {
                            println!("Wrong password.");
                        }
                        if let Some(h) = hint.filter(|h| !h.is_empty()) {
                            println!("Hint: {h}");
                        }
                        let pw = crate::prompt_secret("Two-step verification password")?;
                        app.telegram_login_password(pw.expose().to_string()).await?
                    }
                    TelegramLogin::Done { account } => {
                        println!("Linked as {}", account.name);
                        return Ok(());
                    }
                };
            }
        }
        TelegramCmd::Logout => {
            app.telegram_logout().await?;
            println!("Unlinked; the session was closed in Telegram too.");
        }
        TelegramCmd::Search { text } => {
            let found = telegram_results(app, &text, 50).await?;
            if found.is_empty() {
                println!("Nothing found.");
            } else {
                print_found(&mut Stdout, &found);
                println!("Upload with: reborn upload --telegram {text:?} --pick 1,3");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_are_told_apart() {
        assert!(is_link("https://hoster.example/x"));
        assert!(is_link("MAGNET:?xt=urn"));
        assert!(!is_link("/data/x.nzb"));
        assert!(is_nzb("/data/Peli.NZB"));
        assert_eq!(
            safe_name("Dune: Part Two (2024)"),
            "Dune_ Part Two (2024).nzb"
        );
        assert_eq!(safe_name("../.."), "_.nzb");
        assert_eq!(human(999), "999 B");
        assert_eq!(human(18_400_000_000), "18.4 GB");
    }

    use reborn_core::{ByteRate, ByteSize, Secret};
    use reborn_providers::net_guard::NetPolicy;
    use reborn_renamer::providers::Endpoints;
    use reborn_testkit::metadata_mock::{MOCK_TMDB_KEY, MetadataMock};
    use reborn_testkit::nntp_server::{MockNntp, MockNntpConfig};
    use reborn_worker::secrets::{EnvSecretStore, LayeredStore, SecretStore, names};
    use reborn_worker::{Paths, UsenetProfile, WorkerConfig, WorkerContext};

    struct Captured(Vec<String>);
    impl Out for Captured {
        fn line(&mut self, s: &str) {
            self.0.push(s.to_string());
        }
        fn progress(&mut self, _: &str) {}
    }

    async fn setup(
        temp: &std::path::Path,
        nntp: &MockNntp,
        meta: &MetadataMock,
    ) -> (Arc<LocalService>, RenamerState) {
        let secrets = Arc::new(LayeredStore {
            env: EnvSecretStore,
            keyring: None,
            session: Default::default(),
        });
        secrets
            .session
            .set(&names::usenet_password("destino"), &Secret::new("pw"))
            .unwrap();
        secrets
            .session
            .set("media_renamer.tmdb_api_key", &Secret::new(MOCK_TMDB_KEY))
            .unwrap();
        let mut config = WorkerConfig {
            usenet_profiles: vec![UsenetProfile {
                name: "destino".into(),
                host: "127.0.0.1".into(),
                port: nntp.addr.port(),
                tls: false,
                username: Some("user".into()),
                max_connections: 2,
                newsgroups: vec!["alt.binaries.test".into()],
                segment_size: ByteSize(16_384),
                ca_pem: None,
                role: None,
                enabled: true,
            }],
            active_usenet_profile: Some("destino".into()),
            output_dir: Some(temp.join("salida")),
            ..WorkerConfig::default()
        };
        config.limits.buffer_budget = ByteSize(4 * 1024 * 1024);
        config.limits.upload = ByteRate::UNLIMITED;
        config.coordinator.enabled = false;
        let mut ctx = WorkerContext::open(Paths::under(temp), config, secrets.clone()).unwrap();
        ctx.overrides.policy = NetPolicy::LOCAL_TESTING;
        let app = Arc::new(
            LocalService::from_context_with_queue(ctx, secrets.clone(), true, "cli-test.json")
                .unwrap(),
        );
        let renamer = RenamerState::with_endpoints(
            secrets,
            temp.join("history.jsonl"),
            Endpoints {
                tmdb: meta.tmdb_base(),
                tvdb: meta.tvdb_base(),
                policy: NetPolicy::LOCAL_TESTING,
                min_interval: Duration::ZERO,
            },
        );
        (app, renamer)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn upload_identifies_uploads_and_writes_the_nzb() {
        let temp = tempfile::tempdir().unwrap();
        let nntp = MockNntp::start(MockNntpConfig {
            credentials: Some(("user".into(), "pw".into())),
            ..Default::default()
        })
        .await;
        let meta = MetadataMock::start().await;
        let (app, renamer) = setup(temp.path(), &nntp, &meta).await;
        let movies = temp.path().join("pelis");
        std::fs::create_dir_all(&movies).unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(movies.join("Alien.1979.1080p.BluRay.mkv"), &data).unwrap();

        // a dry run identifies and shows, uploads nothing
        let mut out = Captured(Vec::new());
        let args = UploadArgs {
            inputs: vec![movies.to_string_lossy().into_owned()],
            mode: ModeArg::Movies,
            dry_run: true,
            ..Default::default()
        };
        run_upload(&app, &renamer, args, &mut out).await.unwrap();
        let text = out.0.join("\n");
        assert!(text.contains("tmdb:348"), "{text}");
        assert!(text.contains("--language"), "{text}");
        assert!(text.contains("0 of 1 ready (dry run"), "{text}");
        assert_eq!(nntp.article_count(), 0);
        renamer.clear(scope()).await.unwrap();

        // the upload
        let nzb_dir = temp.path().join("nzb");
        let mut out = Captured(Vec::new());
        let args = UploadArgs {
            inputs: vec![movies.to_string_lossy().into_owned()],
            mode: ModeArg::Movies,
            nzb_dir: Some(nzb_dir.clone()),
            language: vec!["spa".into()],
            ..Default::default()
        };
        let r = run_upload(&app, &renamer, args, &mut out).await;
        let text = out.0.join("\n");
        r.unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert!(text.contains("done:"), "{text}");
        assert!(nntp.article_count() > 0);
        let nzbs: Vec<_> = std::fs::read_dir(&nzb_dir).unwrap().flatten().collect();
        assert_eq!(nzbs.len(), 1, "{text}");
        let nzb = std::fs::read_to_string(nzbs[0].path()).unwrap();
        assert!(nzb.contains("<nzb"), "{nzb}");
        // the list is empty again: what was uploaded left it
        assert!(renamer.state(scope()).await.unwrap().items.is_empty());

        // nothing given, nothing done
        let err = run_upload(
            &app,
            &renamer,
            UploadArgs::default(),
            &mut Captured(Vec::new()),
        )
        .await
        .unwrap_err();
        assert!(err.contains("nothing to upload"));
        app.shutdown().await;
    }

    fn seven_zip(name: &str, data: &[u8]) -> Vec<u8> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut archive = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
        archive
            .push_archive_entry(ArchiveEntry::new_file(name), Some(data))
            .unwrap();
        archive.finish().unwrap().into_inner()
    }

    async fn clean(app: &LocalService) {
        let copies = app.copies();
        tokio::task::spawn_blocking(move || copies.clean())
            .await
            .unwrap();
    }

    /// Removing runs on its own thread.
    async fn wait_removed(path: &std::path::Path) {
        for _ in 0..200 {
            if !path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{} was not removed", path.display());
    }

    /// A download or an extraction takes as much disk as the video: it stays
    /// while the list or an upload needs it, and no longer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn copies_on_disk_go_when_nothing_needs_them() {
        use reborn_testkit::http_origin::{FileSpec, HttpOrigin};

        let temp = tempfile::tempdir().unwrap();
        let nntp = MockNntp::start(MockNntpConfig {
            credentials: Some(("user".into(), "pw".into())),
            ..Default::default()
        })
        .await;
        let meta = MetadataMock::start().await;
        let origin = HttpOrigin::start().await;
        let (app, renamer) = setup(temp.path(), &nntp, &meta).await;
        renamer.clean_copies(app.copies());
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let archive = seven_zip("Alien.1979.1080p.BluRay.mkv", &data);

        // from a link: downloaded, extracted and waiting in the list
        let links: Vec<_> = archive
            .chunks(archive.len().div_ceil(2))
            .enumerate()
            .map(|(i, volume)| {
                let name = format!("Alien.7z.{:03}", i + 1);
                origin.add(&name, FileSpec::from_bytes(volume.to_vec()))
            })
            .collect();
        let req = LinkRequest {
            link: links.join("\n"),
            mode: ScanMode::Movies,
            password: None,
            direct: Some(true),
            allow_download: Some(true),
        };
        let download = upload::DirectDownload::default();
        let report = upload::add_link(&app, &renamer, &download, req, None)
            .await
            .unwrap();
        assert_eq!(report.added, 1);
        let copy = report.downloaded_path.unwrap();
        clean(&app).await;
        assert!(copy.join("extracted").is_dir(), "still in the list");

        // uploaded: nothing of it is left
        let ids = report.added_ids;
        renamer.identify(ids.clone(), scope()).await.unwrap();
        renamer
            .set_upload_languages(ids.clone(), vec!["spa".into()], true)
            .await
            .unwrap();
        let started = upload::start(&app, &renamer, ids.clone(), None)
            .await
            .unwrap();
        assert_eq!(started.started, ids, "{:?}", started.failed);
        let id = app.local_uploads()[0].id.clone();
        wait(&app, std::slice::from_ref(&id), &mut Captured(Vec::new()))
            .await
            .unwrap();
        assert_eq!(app.local_uploads()[0].state, LocalUploadState::Done);
        wait_removed(&copy).await;
        assert_eq!(
            upload::fresh(&app, id).await.unwrap_err(),
            "upload_copy_removed"
        );

        // from a 7z of the user: only what was extracted goes
        let own = temp.path().join("Alien.7z");
        std::fs::write(&own, &archive).unwrap();
        let paths = vec![own.to_string_lossy().into_owned()];
        let report = upload::add_archives(&app, &renamer, paths, ScanMode::Movies, None)
            .await
            .unwrap();
        assert_eq!(report.added, 1);
        let extracted = app.data_dir().join("7z-extracted");
        let copy = std::fs::read_dir(&extracted)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        clean(&app).await;
        assert!(copy.is_dir(), "still in the list");
        renamer.remove(report.added_ids, scope()).await.unwrap();
        wait_removed(&copy).await;
        assert_eq!(std::fs::read(&own).unwrap(), archive);
        app.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_needs_exactly_one_item_and_fixes_an_ambiguous_one() {
        let temp = tempfile::tempdir().unwrap();
        let nntp = MockNntp::start(MockNntpConfig::default()).await;
        let meta = MetadataMock::start().await;
        let (app, renamer) = setup(temp.path(), &nntp, &meta).await;
        let movies = temp.path().join("pelis");
        std::fs::create_dir_all(&movies).unwrap();
        // two Dunes (1984 and 2021): no year, no automatic pick
        std::fs::write(movies.join("Dune.mkv"), vec![1u8; 4096]).unwrap();

        let mut out = Captured(Vec::new());
        let args = UploadArgs {
            inputs: vec![movies.to_string_lossy().into_owned()],
            mode: ModeArg::Movies,
            matched: Some("tmdb:841".into()),
            dry_run: true,
            ..Default::default()
        };
        run_upload(&app, &renamer, args, &mut out).await.unwrap();
        let text = out.0.join("\n");
        assert!(text.contains("tmdb:841"), "{text}");
        assert!(text.contains("(1984)"), "{text}");

        std::fs::write(movies.join("Alien.1979.mkv"), vec![2u8; 4096]).unwrap();
        renamer.clear(scope()).await.unwrap();
        let args = UploadArgs {
            inputs: vec![movies.to_string_lossy().into_owned()],
            mode: ModeArg::Movies,
            matched: Some("tmdb:841".into()),
            dry_run: true,
            ..Default::default()
        };
        let err = run_upload(&app, &renamer, args, &mut Captured(Vec::new()))
            .await
            .unwrap_err();
        assert!(err.contains("exactly one item"), "{err}");
        app.shutdown().await;
    }
}
