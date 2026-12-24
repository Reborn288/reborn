// Typed wrappers over the Tauri commands (see src-tauri/src/lib.rs).
import { Channel, invoke } from "@tauri-apps/api/core";
import { SPEED_LABEL, speedUnit } from "./units";

declare global {
  interface Window { __TAURI_INTERNALS__?: unknown }
}

const mockMode = import.meta.env.DEV && import.meta.env.VITE_MOCK === "1";
export function isWeb(): boolean {
  return typeof window !== "undefined" && !window.__TAURI_INTERNALS__ && !mockMode;
}

/** The interface of the web build: the real one, or `VITE_MOCK=1` with
 * `?web=1` (commands still go to the mocks). */
export function webUi(): boolean {
  return isWeb() || (mockMode && typeof location !== "undefined" && new URLSearchParams(location.search).has("web"));
}

export interface WebSession { csrf: string | null; authenticated?: boolean; passwordRequired?: boolean }
let currentSession: WebSession | null = null;
let pendingSession: Promise<WebSession> | null = null;
const authEvent = "reborn:authentication-required";

export async function webSession(refresh = false): Promise<WebSession> {
  if (!isWeb()) return { csrf: null, authenticated: true };
  if (!refresh && currentSession) return currentSession;
  pendingSession ??= fetch("/api/session", { credentials: "same-origin", cache: "no-store" })
    .then(async (response) => {
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      currentSession = await response.json() as WebSession;
      return currentSession;
    })
    .finally(() => { pendingSession = null; });
  return pendingSession;
}

function post(command: string, csrf: string | null, args: Record<string, unknown> = {}) {
  return fetch(`/api/${command}`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf ?? "" },
    body: JSON.stringify(args),
  });
}

async function result<T>(response: Response): Promise<T> {
  const body = await response.json().catch(() => null);
  if (!response.ok) throw body?.error ?? `HTTP ${response.status}`;
  return body as T;
}

export async function webLogin(password: string): Promise<WebSession> {
  const session = await webSession(true);
  if (session.authenticated) return session;
  const response = await post("login", session.csrf, { password });
  const { csrf } = await result<{ csrf: string }>(response);
  currentSession = { ...session, csrf, authenticated: true };
  return currentSession;
}

export async function webLogout(): Promise<void> {
  await call("logout");
  currentSession = null;
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isWeb()) return invoke<T>(cmd, args);
  const session = await webSession();
  let response = await post(cmd, session.csrf, args);
  if (response.status === 401 || response.status === 403) {
    // The session may have expired or rotated in another tab. The server
    // rejects auth failures before dispatch, so these requests can be retried.
    const updated = await webSession(true);
    if (updated.authenticated === false) window.dispatchEvent(new Event(authEvent));
    else if (updated.csrf !== session.csrf) response = await post(cmd, updated.csrf, args);
  }
  return result<T>(response);
}

export function onAuthenticationRequired(handler: () => void): () => void {
  window.addEventListener(authEvent, handler);
  return () => window.removeEventListener(authEvent, handler);
}

export async function openExternal(url: string): Promise<void> {
  if (isWeb()) { window.open(url, "_blank", "noopener"); return; }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

export interface Progress {
  total_bytes: number;
  total_segments: number;
  bytes_downloaded: number;
  bytes_uploaded: number;
  bytes_confirmed: number;
  segments_confirmed: number;
  segments_skipped: number;
  post_retries: number;
  connections_open?: number;
  /** Already uploaded bytes a resumed job reads again, and how many are done. */
  recheck_total_bytes?: number;
  rechecked_bytes?: number;
}
export interface NetworkOverview {
  jobs_pending: number;
  jobs_active: number;
  workers_active: number;
  files_published_today: number;
  bytes_published_today: number;
  latest_worker_version: string | null;
  min_worker_version?: string | null;
}
/** Collaborators, ranking and catalog progress shared by the coordinator. */
export interface CommunityOverview {
  enabled: boolean;
  generated_at: number;
  upload_bytes_per_sec: number;
  total_bytes_uploaded: number;
  total_jobs_completed: number;
  catalog: { done: number; active: number; pending: number };
  online_count?: number;
  online: {
    nick: string | null;
    you: boolean;
    status: string;
    upload_bytes_per_sec: number;
    uploads: { title: string | null; bytes_total: number; bytes_confirmed: number }[];
  }[];
  ranking: { position: number; nick: string | null; you: boolean; bytes_uploaded: number; jobs_completed: number }[];
  recent: { title: string | null; nick: string | null; completed_at: number }[];
}
export type ErrorKind = "source_changed" | "source" | "usenet" | "account" | "coordinator" | "config" | "other";
export interface RuntimeStatus {
  last_error: { at: number; kind: ErrorKind; message: string; retrying: boolean } | null;
  coordinator_last_contact: number | null;
  coordinator_unreachable_since: number | null;
  lease_expires_at: number | null;
  network: NetworkOverview | null;
  network_at: number | null;
  premium: boolean | null;
  premium_until: number | null;
  premium_checked_at: number | null;
}
export type SourceKind = "alldebrid" | "usenet";
/** Why the worker may or may not work now (timestamps are RFC 3339). */
export type Availability =
  | { state: "available" }
  | { state: "paused" }
  | { state: "resting"; until: string }
  | { state: "outside_schedule"; next_start: string | null }
  | { state: "quota_reached"; resets_at: string }
  | { state: "upload_cap_reached"; limit: number };
export type Day = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";
export const DAYS: Day[] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
/** Mirrors `SchedulePolicy` (crates/worker/src/schedule.rs). Sizes are bytes, times "HH:MM:SS". */
export interface SchedulePolicy {
  break_after_job_minutes?: number | null;
  break_after_bytes?: number | null;
  break_after_active_minutes?: number | null;
  break_minutes?: number | null;
  max_active_minutes_per_day?: number | null;
  daily_download_limit?: number | null;
  daily_upload_limit?: number | null;
  stop_after_upload?: number | null;
  allowed_windows?: { start: string; end: string }[];
  allowed_days?: Day[];
  timezone?: string | null;
}
export type AfterAction = "pause" | "poweroff";
export type AfterScope = "current" | "queue";
export interface AfterPlan {
  action: AfterAction;
  scope: AfterScope;
}
export type ScheduledStopMode =
  | { kind: "finish_current" }
  | { kind: "exact" }
  | { kind: "window"; deadline_at: number };
export interface ScheduledStop {
  action: AfterAction;
  /** Unix timestamp (seconds) when the stop triggers. */
  at: number;
  mode: ScheduledStopMode;
}
export type AfterNotice =
  | { kind: "missed"; at: number; action: AfterAction }
  | { kind: "poweroff_failed"; error: string }
  | { kind: "no_permission"; error: string };
export interface Overview {
  alldebrid_configured: boolean;
  /** The stored AllDebrid key's account is suspended: the worker takes no work. */
  account_suspended?: boolean;
  /** The AllDebrid account is not premium: no hoster jobs until it is. */
  account_not_premium?: boolean;
  /** NZB jobs can be taken: they do not need AllDebrid. */
  nzb_jobs?: boolean;
  proxy_passwords_configured?: { alldebrid: boolean; direct: boolean };
  /** «Subir» can take an AllDebrid link (the account is configured). */
  upload_from_link?: boolean;
  /** «Subir» can take an NZB (a Usenet account to download from is ready). */
  upload_from_nzb?: boolean;
  source: SourceKind | null;
  source_configured: boolean;
  destination_configured: boolean;
  coordinator_joined: boolean;
  keyring_available: boolean;
  coordinator_url: string | null;
  default_coordinator_url: string | null;
  worker_running: boolean;
  worker_error: string | null;
  worker_job: Progress | null;
  current_file: string | null;
  availability: Availability;
  /** Uploaded from this computer in the last 24 hours. */
  uploaded_24h?: number;
  usage: { downloaded_today: number; uploaded_today: number; active_secs_today: number; break_until: string | null; manual_pause: boolean; uploaded_since_reset?: number };
  language: string;
  setup_complete: boolean;
  bytes_down_total: number;
  bytes_up_total: number;
  connections_open: number;
  connections_max: number;
  status: RuntimeStatus;
  app_version: string;
  update_available: string | null;
  update_required_version?: string | null;
  update_status?: UpdateStatus;
  /** Usenet accounts and what each is used for. */
  usenet_accounts?: AccountView[];
  /** Effective checker account, including legacy configurations. */
  checker_profile?: string | null;
  /** Whether host poweroff is allowed in this client. */
  can_poweroff?: boolean;
  /** Scheduled action once the current coordinated upload finishes. */
  after_current?: AfterAction | null;
  /** Scheduled action once local «Subir» uploads finish. */
  upload_after?: AfterPlan | null;
  /** One-shot time-based stop/poweroff plan. */
  scheduled_stop?: ScheduledStop | null;
  /** The time to stop has come: waiting for what is being uploaded. */
  stopping?: AfterAction | null;
  /** Unix timestamp (seconds) when a pending host poweroff will fire. */
  poweroff_at?: number | null;
  /** What went wrong with a stop, until dismissed. */
  after_notice?: AfterNotice | null;
}
export type UsenetRole = "download" | "upload" | "both" | "checker";
export type UpdateState =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "ready_to_restart"
  | "restarting"
  | "error";

export interface UpdateStatus {
  current_version: string;
  latest_version: string | null;
  state: UpdateState;
  can_self_update: boolean;
  cannot_update_reason: string | null;
  auto_update_enabled: boolean;
  release_url: string | null;
  notes: string | null;
  error: string | null;
  checked_at: number | null;
  downloaded_bytes: number;
  total_bytes: number | null;
}

export interface AccountView {
  name: string;
  host: string;
  role: UsenetRole | null;
  connections: number;
  ready: boolean;
  enabled?: boolean;
  /** Bytes posted through this account since the worker started. */
  bytes_up_total?: number;
}
export const MAX_USENET_ACCOUNTS = 5;
export const roleUploads = (r: UsenetRole | null | undefined) => r === "upload" || r === "both";
export const roleDownloads = (r: UsenetRole | null | undefined) => r === "download" || r === "both";
export interface UsenetProfile {
  name: string;
  host: string;
  port: number;
  tls: boolean;
  username: string | null;
  /** Maximum connections Reborn uses for this account's transfers. */
  max_connections: number;
  newsgroups: string[];
  segment_size: number;
  ca_pem?: string | null;
  /** What the account is for (absent in configs from before roles). */
  role?: UsenetRole | null;
  enabled?: boolean;
}
export type ProxyProvider = "alldebrid" | "direct";
export interface ProviderProxy {
  enabled: boolean;
  url?: string | null;
  username?: string | null;
}
export interface NetworkSettings {
  enabled: boolean;
  alldebrid?: ProviderProxy;
  direct?: ProviderProxy;
}
export interface ProxyCheck {
  provider: ProxyProvider;
  via_proxy: boolean;
  proxy_url: string | null;
  public_ip: string;
  mullvad_exit_ip: boolean | null;
  country: string | null;
  city: string | null;
  latency_ms: number;
}
export interface WorkerConfig {
  version: number;
  language: string;
  usenet_profiles: UsenetProfile[];
  active_usenet_profile: string | null;
  limits: { download: number; upload: number; buffer_budget: number; max_concurrent_jobs: number; download_connections?: number };
  schedule: SchedulePolicy;
  coordinator: { enabled: boolean; url: string | null; worker_id: string | null; consent_at: number | null };
  output_dir: string | null;
  /** Upload folders on a server (web/CLI «Subir»). */
  upload_dirs?: string[];
  nick?: string | null;
  source?: SourceKind | null;
  source_usenet_profile?: string | null;
  /** Upload account coordinator jobs post with; null: all of them. */
  collaborate_upload_profile?: string | null;
  /** When absent, a legacy dedicated checker can still be used. */
  checker?: { profile: string | null } | null;
  /** Optional outbound proxy configuration for HTTP providers (disabled by default). */
  network?: NetworkSettings;
}
export interface UsenetCheck {
  connected: boolean;
  authenticated: boolean;
  posting_allowed: boolean | null;
}

export interface TurboStatus {
  /** Windows 11 or later. */
  available: boolean;
  enabled: boolean;
}

export const ipc = {
  turboStatus: () => call<TurboStatus>("turbo_status"),
  turboSet: (enabled: boolean) => call<TurboStatus>("turbo_set", { enabled }),
  overview: () => call<Overview>("overview"),
  community: () => call<CommunityOverview | null>("network_community"),
  getConfig: () => call<WorkerConfig>("get_config"),
  saveConfig: (config: WorkerConfig, restart = false) => call<void>("save_config", { config, restart }),
  setSecret: (kind: "alldebrid" | "usenet" | "proxy", value: string, profile?: string) => call<void>("set_secret", { kind, value, profile }),
  checkNetworkProxy: (provider: ProxyProvider) => call<ProxyCheck>("check_network_proxy", { provider }),
  checkAlldebrid: () => call<{ username: string; premium: boolean; premium_until: number | null }>("check_alldebrid"),
  checkUsenet: (role: "source" | "destination", profile?: string) => call<UsenetCheck>("check_usenet", { role, profile }),
  setManualPause: (paused: boolean) => call<void>("set_manual_pause", { paused }),
  setAfterCurrent: (action: AfterAction | null) => call<void>("set_after_current", { action }),
  setUploadAfter: (plan: AfterPlan | null) => call<void>("set_upload_after", { plan }),
  setScheduledStop: (stop: ScheduledStop | null) => call<void>("set_scheduled_stop", { stop }),
  cancelPoweroff: () => call<void>("cancel_poweroff"),
  poweroffNow: () => call<void>("poweroff_now"),
  dismissAfterNotice: () => call<void>("dismiss_after_notice"),
  resetUploadCap: () => call<void>("reset_upload_cap"),
  join: (url: string, token: string, name: string, consent: boolean) => call<string>("coordinator_join", { url, token, name, consent }),
  setCoordinatorUrl: (url: string) => call<void>("coordinator_set_url", { url }),
  leave: () => call<void>("coordinator_leave"),
  workerStart: () => call<void>("worker_start"),
  workerStop: () => call<void>("worker_stop"),
  updateStatus: () => call<UpdateStatus>("update_status"),
  updateCheck: () => call<UpdateStatus>("update_check"),
  updateApply: () => call<UpdateStatus>("update_apply"),
};

/** Profile names the app uses. */
export const PROFILE = { source: "origen", destination: "destino", checker: "comprobador" } as const;
export const DEFAULT_GROUP = "alt.binaries.flowed";
export const DEFAULT_SEGMENT = 716800;
/** Normalize the form value to the range accepted by the worker. */
export function effectiveConnections(max: number): number {
  return Math.max(1, Math.min(100, Math.round(max || 1)));
}

/**
 * Same rules as the backend (`reborn_protocol::normalize_nick`): spaces and
 * one leading "@" are dropped; only letters, digits, "_", "." and "-", at
 * most 32 characters. `null` = no nick; `undefined` = not valid.
 */
export function normalizeNick(raw: string): string | null | undefined {
  let s = raw.trim();
  if (s.startsWith("@")) s = s.slice(1);
  if (!s) return null;
  if ([...s].length > 32 || !/^[\p{Alphabetic}\p{N}_.-]+$/u.test(s)) return undefined;
  return s;
}

export function formatBytes(n: number): string {
  if (!n || n < 1) return "0 B";
  const u = ["B", "KB", "MB", "GB", "TB", "PB"];
  const i = Math.min(u.length - 1, Math.floor(Math.log10(n) / 3));
  const v = n / 10 ** (i * 3);
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${u[i]}`;
}

/** Speeds are shown in the unit chosen in the left menu (amounts stay in bytes). */
export function formatSpeed(bytesPerSec: number): string {
  const unit = speedUnit();
  const n = unit === "bits" ? bytesPerSec * 8 : bytesPerSec;
  if (!n || n < 1) return `0 ${SPEED_LABEL[unit]}`;
  const u = unit === "bits" ? ["bps", "Kbps", "Mbps", "Gbps", "Tbps"] : ["B/s", "KB/s", "MB/s", "GB/s", "TB/s"];
  const i = Math.min(u.length - 1, Math.floor(Math.log10(n) / 3));
  const v = n / 10 ** (i * 3);
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${u[i]}`;
}

// ---------------------------------------------------------------------------
// «Renombrador multimedia» (src-tauri/src/media_renamer/commands.rs). Local
// renaming only: nothing here touches the worker or the coordinator.

export type MediaKind = "movie" | "tv";
export type ScanMode = "auto" | "movies" | "tv";
export type RenameStatus = "unidentified" | "needs_choice" | "ready" | "unchanged" | "conflict" | "error" | "renamed";
export interface Candidate {
  provider: "tmdb" | "tvdb";
  kind: MediaKind;
  id: string;
  title: string;
  original_title: string;
  year: number;
  overview: string;
  has_poster: boolean;
  score: number;
  tmdb_id: string;
  tvdb_id: string;
  release_date: string;
}
export interface FileMove {
  from: string;
  to: string;
  from_name: string;
  to_name: string;
}
/** Where a «Subir» item is streamed from (absent = files on this computer;
 * `disk` = read from inside archives on this computer). */
export type RemoteOrigin = "browser" | "alldebrid" | "direct" | "nzb" | "disk" | "telegram";
/** A file read from inside a `.rar` set (`rar`) or joined from `.001`… pieces (`split`). */
export type ArchiveKind = "rar" | "split" | "zip";
export interface RenameItem {
  id: number;
  kind: MediaKind;
  origin?: RemoteOrigin;
  archive?: ArchiveKind;
  folder: string;
  original: string;
  proposed: string | null;
  moves: FileMove[];
  title: string;
  year: number;
  season: number;
  episodes: number[];
  audio_languages: string[];
  catalog_identity?: CatalogIdentity;
  details: {
    source: "xml" | "library" | "native" | "none";
    video_format: string;
    resolution: string;
    video_codec: string;
    hdr: string;
    audio: { codec: string; channels: string; language: string }[];
    size: number;
    duration_secs?: number | null;
    container_title?: string;
    /** Typed in by hand. */
    manual?: boolean;
    /** Video height (0 = unknown). */
    height?: number;
  };
  candidates: Candidate[];
  chosen: Candidate | null;
  auto_chosen: boolean;
  match_source?: string;
  warnings?: string[];
  status: RenameStatus;
  problem: string | null;
}
/** Technical data typed in by hand for an item (`mr_set_details`). */
export interface ManualDetails {
  height: number;
  video_codec: string;
  hdr_format: string;
  audio: { codec: string; channels: number; language: string }[];
}
export interface RenamerOptions {
  tv_organize: boolean;
  tv_root: string | null;
}
export interface RenamerState {
  items: RenameItem[];
  options: RenamerOptions;
  can_undo: boolean;
  keys: { tmdb: boolean; tvdb: boolean; tvdb_pin: boolean };
  mediainfo_library: string | null;
  mediainfo_version: string | null;
  scan?: { added: number; found_video: boolean; unreadable: number; limited: boolean };
}
export interface RenameReport {
  renamed: number;
  skipped: number;
  failed: [number, string][];
}

export interface RenameHistoryEntry {
  timestamp: number;
  action: "rename" | "undo" | string;
  kind: MediaKind | string;
  from: string;
  to: string;
  tmdb_id?: string | null;
  tvdb_id?: string | null;
  match_source?: string | null;
  warnings: string[];
}

/** The renamer's commands. `scope: "upload"` works on the «Subir» tab's own
 * list, which only proposes names (nothing is renamed on disk). */
function renamerApi(scope?: "upload") {
  const s = scope ? { scope } : {};
  return {
    state: () => call<RenamerState>("mr_state", s),
    scan: (paths: string[], mode: ScanMode) => call<RenamerState>("mr_scan", { paths, mode, ...s }),
    clear: () => call<RenamerState>("mr_clear", s),
    remove: (ids: number[]) => call<RenamerState>("mr_remove", { ids, ...s }),
    identify: (ids: number[]) => call<RenamerState>("mr_identify", { ids, ...s }),
    search: (id: number, kind: MediaKind, query: string, year: number | null) => call<RenamerState>("mr_search", { id, kind, query, year, ...s }),
    choose: (ids: number[], candidate: Candidate) => call<RenamerState>("mr_choose", { ids, candidate, ...s }),
    setEpisode: (id: number, season: number, episodes: number[]) => call<RenamerState>("mr_set_episode", { id, season, episodes, ...s }),
    setKind: (id: number, kind: MediaKind) => call<RenamerState>("mr_set_kind", { id, kind, ...s }),
    setLanguages: (id: number, languages: string[]) => call<RenamerState>("mr_set_languages", { id, languages, ...s }),
    setDetails: (id: number, details: ManualDetails) => call<RenamerState>("mr_set_details", { id, details, ...s }),
    setOptions: (options: RenamerOptions) => call<RenamerState>("mr_set_options", { options }),
    rename: (ids: number[]) => call<{ report: RenameReport; state: RenamerState }>("mr_rename", { ids }),
    undo: () => call<{ report: RenameReport; state: RenamerState }>("mr_undo"),
    history: (limit = 100) => call<RenameHistoryEntry[]>("mr_history", { limit }),
    setKey: (kind: "tmdb" | "tvdb" | "tvdb_pin", value: string) => call<RenamerState>("mr_set_key", { kind, value }),
  };
}
export type RenamerApi = ReturnType<typeof renamerApi>;
export const renamer = renamerApi();
export const uploadRenamer = {
  ...renamerApi("upload"),
  setLanguagesBulk: (ids: number[], languages: string[], replace: boolean) =>
    call<RenamerState>("up_set_languages", { ids, languages, replace }),
};

// ---------------------------------------------------------------------------
// «Subir» (src-tauri/src/upload.rs): local files → Usenet, with an in-memory
// NZB and a local manifest. Joined coordinators receive supported metadata.

export type LocalUploadState = "queued" | "running" | "done" | "failed" | "cancelled" | "duplicate";
export type LocalPublicationStatus = "submitted" | "unsupported" | "failed";
export interface CatalogIdentity {
  kind: MediaKind;
  tmdb_id: number | null;
  tvdb_id: number | null;
  season: number | null;
  episodes: number[];
}
export interface PublicationReview {
  visible_in_api: boolean;
  verified: boolean;
  identification_confirmed: boolean;
  unavailable: boolean;
}
export interface CatalogVersion {
  title: string | null;
  year: number | null;
  season: number | null;
  episodes: number[];
  resolution: string | null;
  quality: string | null;
  quality_extra: string | null;
  edition: string | null;
  hdr: string | null;
  video: string | null;
  audio: string | null;
  audio_codecs: string | null;
  audio_channels: string | null;
  subtitles: string | null;
  size_bytes: number;
  published_at: number;
  media_info: {
    width: number;
    height: number;
    duration_secs?: number | null;
    container_ext: string;
    audio: { codec: string; channels: number; language: string }[];
    subtitles: { language: string; forced: boolean }[];
  } | null;
  publication: PublicationReview;
}
export interface CatalogVersions {
  versions: CatalogVersion[];
  has_more: boolean;
}
export interface PublicationReviewEntry {
  job_id: string;
  publication: PublicationReview;
}
export interface LocalUpload {
  id: string;
  title: string;
  /** Upload account chosen; `null` = every upload account. */
  account: string | null;
  files: { name: string; folder: string[]; size: number }[];
  total_bytes: number;
  state: LocalUploadState;
  coordinator: LocalPublicationStatus | null;
  publication_retry_available: boolean;
  catalog_identity?: CatalogIdentity;
  progress: Progress;
  nzb_available: boolean;
  manifest_path: string | null;
  error: string | null;
  warnings: string[];
  created_at: number;
  finished_at: number | null;
  /** Paused from «Subir» (its own pause; «Colaborar»'s pause does not apply). */
  paused?: boolean;
  /** Streamed from an AllDebrid link or an NZB; `null` = local files. */
  origin?: RemoteOrigin | null;
}
/** Items added from a link, NZB or archives; archives left out (compressed,
 * incomplete, unreadable) and encrypted ones whose password is missing or wrong. */
export interface RemoteAddReport {
  added: number;
  added_ids?: number[];
  downloaded_ids?: number[];
  archives: number;
  locked?: number;
  /** Files left out because they are not video (a disc image…): names. */
  skipped?: string[];
  /** Incomplete multi-volume sets, reported by archive name. */
  incomplete?: string[];
  /** Local copy created after explicitly allowing a full direct download. */
  downloaded_path?: string;
  state: RenamerState;
}
export interface DirectDownloadProgress {
  downloaded_bytes: number;
  total_bytes: number;
  bytes_per_second: number;
}

export type StremioKind = "movie" | "series";
export interface StremioAddon {
  name: string;
  types: StremioKind[];
  catalogs: { id: string; kind: StremioKind; name: string; search: boolean; search_required: boolean }[];
  episode_catalog: boolean;
}
export interface StremioTitle {
  id: string;
  name: string;
  poster_id?: number;
}
export interface StremioSavedAddon {
  id: string;
  name: string;
}
export interface StremioAddonConnection {
  addon: StremioAddon;
  saved?: StremioSavedAddon;
}
export interface StremioEpisode {
  id: string;
  title: string;
  season?: number;
  episode?: number;
}
export interface StremioStreams {
  streams: { id: number; name: string; description?: string }[];
  unsupported: number;
}

export const stremio = {
  connect: (manifestUrl: string) => call<StremioAddonConnection>("up_addon_connect", { manifestUrl }),
  list: () => call<StremioSavedAddon[]>("up_addon_list"),
  open: (id: string) => call<StremioAddon>("up_addon_open", { id }),
  remove: (id: string) => call<void>("up_addon_remove", { id }),
  catalog: (kind: StremioKind, catalogId: string, search?: string) =>
    call<StremioTitle[]>("up_addon_catalog", { kind, catalogId, search: search ?? null }),
  poster: (posterId: number) => call<string | null>("up_addon_poster", { posterId }),
  episodes: (id: string) => call<StremioEpisode[]>("up_addon_episodes", { id }),
  streams: (kind: StremioKind, id: string) => call<StremioStreams>("up_addon_streams", { kind, id }),
};

export type LinkKind = "movie" | "series";
export type LinkProvider = "torrentio" | "peerflix" | "addons" | "nebula";
export interface LinkTitle {
  id: string;
  kind: LinkKind;
  name: string;
  year: string;
  /** Only from TMDB; otherwise it is asked for by its id. */
  poster: string | null;
}
export interface LinkSheet extends LinkTitle {
  tmdb_id: number | null;
  overview: string;
  seasons: { season: number; episodes: LinkEpisode[] }[];
  /** Some season is numbered in another way on TMDB. */
  renumbered: boolean;
}
export interface LinkEpisode {
  episode: number;
  name: string;
  date: string;
  /** Season and number on TMDB: what requests and Reborn's catalog call it. */
  tmdb: [number, number][];
  in_reborn: boolean;
}
export interface LinkVersion {
  id: number;
  found_in: string[];
  release: string;
  file: string | null;
  quality: string;
  resolution: number;
  audio: ("cast" | "lat" | "esp" | "eng" | "multi")[];
  size: number | null;
  seeders: number;
  torrent: boolean;
  /** Whether it can be downloaded at once; null: not asked yet. */
  cached: boolean | null;
  /** The Nebula reference to ask for before using it. */
  nebula: string | null;
  details: string | null;
  /** The languages are what its uploader said. */
  declared: boolean;
  warnings: ("other_title" | "odd_length")[];
}
export interface LinkDirect { url: string; name: string; size: number }
export interface LinkNebula { ready: boolean; updating: boolean; links: number; updated: number; error?: string }
export interface LinkQuery {
  id: string;
  kind: LinkKind;
  season: number | null;
  episode: number | null;
  tmdb_id: number | null;
  tmdb: [number, number][];
  any_language: boolean;
  providers: LinkProvider[];
}
export interface LinkTrack {
  track: number;
  tag: string;
  codec: string;
  channels: number;
  language: string | null;
  probability: number;
  votes: number;
  samples: number;
}
export interface LinkHeard { tracks: LinkTrack[]; duration: number }
export interface LinkClip extends LinkHeard { audio: string }
export interface LinkListener {
  state: "unsupported" | "absent" | "installing" | "ready";
  download: number;
  disk: number;
  done: number;
  error?: string;
}

/** «Buscar enlaces». */
export const links = {
  search: (query: string, kind: LinkKind) => call<LinkTitle[]>("lk_search", { query, kind }),
  title: (id: string, kind: LinkKind) => call<LinkSheet>("lk_title", { id, kind }),
  poster: (id: string) => call<string | null>("lk_poster", { id }),
  versions: (query: LinkQuery) =>
    call<{ versions: LinkVersion[]; failed: string[] }>("lk_versions", { query }),
  check: (ids: number[]) => call<Record<number, boolean>>("lk_check", { ids }),
  send: (ids: number[], kind: LinkKind, tmdbId: number | null) =>
    call<{ sent: number[]; failed: [number, string][]; added: number; identified: number; skipped: string[] }>("lk_send", { ids, kind, tmdbId }),
  direct: (id: number) => call<LinkDirect>("lk_direct", { id }),
  magnets: (ids: number[]) => call<Record<number, string>>("lk_magnets", { ids }),
  nebula: () => call<LinkNebula>("lk_nebula"),
  nebulaUpdate: () => call<LinkNebula>("lk_nebula_update"),
  nebulaResolved: (reference: string, url: string, previous: string | null) => call<null>("lk_nebula_resolved", { reference, url, previous }),
  listener: () => call<LinkListener>("lk_listener"),
  listenerInstall: () => call<LinkListener>("lk_listener_install"),
  listenerRemove: () => call<LinkListener>("lk_listener_remove"),
  listen: (id: number) => call<LinkHeard>("lk_listen", { id }),
  clip: (id: number, track: number, fromSecs: number) => call<LinkClip>("lk_clip", { id, track, fromSecs }),
};

export const uploads = {
  start: (ids: number[], account: string | null) => call<{ started: number[]; failed: [number, string][]; state: RenamerState }>("up_start", { ids, account }),
  list: () => call<LocalUpload[]>("up_list"),
  retryPublication: (id: string) => call<LocalPublicationStatus>("up_retry_publication", { id }),
  catalogVersions: (queries: CatalogIdentity[], offset = 0) => call<{ results: CatalogVersions[] } | null>("up_catalog_versions", { queries, offset }),
  publicationStatus: (jobIds: string[]) => call<{ publications: PublicationReviewEntry[] } | null>("up_publication_status", { jobIds }),
  pause: (id: string, paused: boolean) => call<boolean>("up_pause", { id, paused }),
  cancel: (id: string) => call<boolean>("up_cancel", { id }),
  dismiss: (id: string) => call<boolean>("up_dismiss", { id }),
  /** Queues a finished upload again from scratch (new articles, no checkpoints); returns the new id. */
  fresh: (id: string) => call<string>("up_fresh", { id }),
  nzb: (id: string) => call<string | null>("up_nzb", { id }),
  /** Opens the main video of «Subir» item `id` before uploading it: in VLC
   * (or the default app) on the desktop, in a new tab in the web interface.
   * `url` is the stream's address, to open it in another player. */
  preview: (id: number) => preview(id),
  /** Adds videos from AllDebrid or direct HTTPS files, with optional local download. */
  addLink: (link: string, mode: ScanMode, password?: string, direct = false, allowDownload = false, download?: { id: string; onProgress: (progress: DirectDownloadProgress) => void }) =>
    call<RemoteAddReport>("up_add_link", {
      link, mode, password: password ?? null, direct, allowDownload,
      // a Channel only exists in the desktop app: the web shows no percentage
      download: download ? { id: download.id, progress: isWeb() ? null : new Channel(download.onProgress) } : null,
    }),
  addAddonStream: (streamId: number, mode: ScanMode) =>
    call<RemoteAddReport>("up_add_addon_stream", { streamId, mode }),
  cancelDownload: (downloadId: string) => call<boolean>("up_cancel_direct_download", { downloadId }),
  /** Adds the videos of NZB files (downloaded from Usenet while uploading). */
  addNzb: (paths: string[], mode: ScanMode) => call<RemoteAddReport>("up_add_nzb", { paths, mode }),
  /** Adds the videos inside archives (.rar sets, .001 splits) under files or folders, read without extracting. */
  addArchives: (paths: string[], mode: ScanMode, password?: string) => call<RemoteAddReport>("up_add_archives", { paths, mode, password: password ?? null }),
  /** Adds Telegram files chosen in a search, read from Telegram while uploading. */
  addTelegram: (files: TgFileRef[], mode: ScanMode, password?: string) => call<RemoteAddReport>("up_add_telegram", { files, mode, password: password ?? null }),
  /** Web interface: files of this computer, read through the browser while uploading. */
  addBrowser: (files: { name: string; size: number; fingerprint: string }[], mode: ScanMode, password?: string) =>
    call<RemoteAddReport>("up_add_browser", { files, mode, password: password ?? null }),
  /** Web interface: browsers connected as an origin and files the server waits for. */
  browserStatus: () => call<{ connected: number; waiting: { name: string; size: number; fingerprint: string }[] }>("browser_status"),
  /** Web interface: an NZB file chosen in the browser. */
  addNzbUpload: (file: File, mode: ScanMode) => addNzbUpload(file, mode),
};

export interface PreviewReport {
  /** `vlc`, `iina`, `mpv`, `default` (desktop) or `browser` (web). */
  player: string;
  url: string | null;
}

async function preview(id: number): Promise<PreviewReport> {
  if (!isWeb()) return call<PreviewReport>("up_preview", { id });
  // opened before waiting, so the browser does not block it as a popup
  const tab = window.open("", "_blank");
  try {
    const r = await call<{ kind: "stream"; path: string }>("up_preview", { id });
    const url = new URL(r.path, location.origin).href;
    if (tab) { tab.opener = null; tab.location.href = url; }
    return { player: "browser", url };
  } catch (e) {
    tab?.close();
    throw e;
  }
}

// ---------------------------------------------------------------------------
// «Catálogo» (src-tauri/src/catalog.rs): the coordinator's whole catalogue by
// title, filtered and paged; `null` when the coordinator has no catalogue tab
// (older) or the app is not joined to one.

export type CatalogSort = "newest" | "oldest" | "largest" | "smallest" | "title" | "year" | "versions";
export type CatalogReviewFilter = "visible" | "pending" | "verified" | "unavailable";
export interface CatalogBrowseRequest {
  kind?: "movie" | "tv" | null;
  search?: string | null;
  resolutions?: string[];
  sources?: string[];
  hdr?: string[];
  video_codecs?: string[];
  audio_languages?: string[];
  subtitle_languages?: string[];
  genres?: number[];
  year_min?: number | null;
  year_max?: number | null;
  size_min?: number | null;
  size_max?: number | null;
  review?: CatalogReviewFilter | null;
  versions?: "single" | "multiple" | null;
  mine?: boolean;
  sort?: CatalogSort;
  page?: number;
  page_size?: number;
}
export interface CatalogBrowseVersion extends CatalogVersion {
  /** Opaque, short-lived token to watch it. */
  preview: string;
  mine: boolean;
  /** Passes the version filters. */
  matches: boolean;
  files: number;
}
export interface CatalogTitle {
  kind: "movie" | "tv";
  tmdb_id: number | null;
  tvdb_id: number | null;
  title: string | null;
  year: number | null;
  poster_path: string | null;
  genres: string[];
  version_count: number;
  matching_count: number;
  versions: CatalogBrowseVersion[];
}
export interface CatalogBrowseResponse { titles: CatalogTitle[]; total: number; has_more: boolean }
export interface CatalogFacetValue { value: string; count: number }
export interface CatalogFacets {
  resolutions: CatalogFacetValue[];
  sources: CatalogFacetValue[];
  hdr: CatalogFacetValue[];
  video_codecs: CatalogFacetValue[];
  audio_languages: CatalogFacetValue[];
  subtitle_languages: CatalogFacetValue[];
  genres: { id: number; name: string; count: number }[];
  year_min: number | null;
  year_max: number | null;
  versions: number;
  titles: number;
  /** False while the coordinator is still indexing older versions. */
  complete: boolean;
}
export interface CatalogTitleVersionsRequest {
  kind: "movie" | "tv";
  tmdb_id: number | null;
  tvdb_id: number | null;
  season?: number | null;
  offset?: number;
  filters?: CatalogBrowseRequest | null;
}

export const catalog = {
  browse: (request: CatalogBrowseRequest) => call<CatalogBrowseResponse | null>("catalog_browse", { request }),
  facets: () => call<CatalogFacets | null>("catalog_facets"),
  titleVersions: (request: CatalogTitleVersionsRequest) =>
    call<{ versions: CatalogBrowseVersion[]; has_more: boolean } | null>("catalog_title_versions", { request }),
  /** Watches a version: its NZB is read with the download account and
   * streamed to VLC (or the default app); a new tab in the web interface. */
  preview: (token: string) => catalogPreview(token),
  downloadNzb: (token: string) => catalogDownloadNzb(token),
};

async function catalogDownloadNzb(token: string): Promise<"downloadStarted" | "downloadSaved" | "downloadCancelled"> {
  if (!isWeb() && !mockMode) {
    const saved = await call<boolean>("catalog_download_nzb", { preview: token });
    return saved ? "downloadSaved" : "downloadCancelled";
  }
  const result = await call<{ name: string; nzb_xml: string }>("catalog_download_nzb", { preview: token });
  const url = URL.createObjectURL(new Blob([result.nzb_xml], { type: "application/x-nzb" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = result.name;
  try {
    document.body.append(link);
    link.click();
    return "downloadStarted";
  } finally {
    link.remove();
    // Let the browser consume the URL before releasing it.
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}

async function catalogPreview(token: string): Promise<PreviewReport> {
  if (!isWeb()) return call<PreviewReport>("catalog_preview", { preview: token });
  const tab = window.open("", "_blank");
  try {
    const r = await call<{ kind: "stream"; path: string }>("catalog_preview", { preview: token });
    const url = new URL(r.path, location.origin).href;
    if (tab) { tab.opener = null; tab.location.href = url; }
    return { player: "browser", url };
  } catch (e) {
    tab?.close();
    throw e;
  }
}

// ---------------------------------------------------------------------------
// Telegram (src-tauri/src/telegram.rs): the user's own account, linked in
// Ajustes with their api_id/api_hash; searched from «Subir».

/** 64-bit ids are strings (JavaScript numbers would round them). */
export type TgPeer = { kind: "user"; id: string; access_hash: string } | { kind: "chat"; id: string } | { kind: "channel"; id: string; access_hash: string };
/** A file of a Telegram message (opaque to the UI except name and size). */
export interface TgFileRef { peer: TgPeer; msg_id: number; doc_id: string; access_hash: string; file_reference: string; dc_id: number; size: number; name: string; text?: string | null }
export interface TgFound { file: TgFileRef; chat: string; date: number; mime: string; caption: string | null }
export interface TgUser { id: string; name: string; username: string | null }
export interface TelegramStatus { api_configured: boolean; api_id: number | null; linked: boolean; account: TgUser | null }
export type TelegramLogin =
  | { step: "qr"; url: string; svg: string; expires: number }
  | { step: "code" }
  | { step: "password"; hint: string | null; wrong: boolean }
  | { step: "done"; account: TgUser };
export interface TelegramSearchPage { results: TgFound[]; next: string | null }

export interface FsEntry { name: string; path: string; dir: boolean; size: number }
export interface FsListing { path: string | null; parent: string | null; entries: FsEntry[]; truncated: boolean }
/** Upload folders of the server (web interface). */
export const fs = {
  browse: (path: string | null) => call<FsListing>("fs_browse", { path }),
};

/** Sends an NZB chosen in the browser to the server (web interface). */
async function addNzbUpload(file: File, mode: ScanMode): Promise<RemoteAddReport> {
  if (!isWeb()) return invoke<RemoteAddReport>("up_add_nzb_upload", { name: file.name, mode, size: file.size });
  const send = (csrf: string | null) => fetch(`/api/up_add_nzb_upload?${new URLSearchParams({ name: file.name, mode })}`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/octet-stream", "X-CSRF-Token": csrf ?? "" },
    body: file,
  });
  const session = await webSession();
  let response = await send(session.csrf);
  if (response.status === 401 || response.status === 403) {
    const updated = await webSession(true);
    if (updated.authenticated === false) window.dispatchEvent(new Event(authEvent));
    else if (updated.csrf !== session.csrf) response = await send(updated.csrf);
  }
  return result<RemoteAddReport>(response);
}

export const telegram = {
  status: () => call<TelegramStatus>("tg_status"),
  setApi: (apiId: number, apiHash: string) => call<null>("tg_set_api", { apiId, apiHash }),
  forget: () => call<null>("tg_forget"),
  /** Starts or continues the QR login: call it every few seconds while shown. */
  loginQr: () => call<TelegramLogin>("tg_login_qr"),
  loginPhone: (phone: string) => call<TelegramLogin>("tg_login_phone", { phone }),
  loginCode: (code: string) => call<TelegramLogin>("tg_login_code", { code }),
  loginPassword: (password: string) => call<TelegramLogin>("tg_login_password", { password }),
  loginCancel: () => call<null>("tg_login_cancel"),
  logout: () => call<null>("tg_logout"),
  search: (query: string, cursor?: string | null) => call<TelegramSearchPage>("tg_search", { query, cursor: cursor ?? null }),
};

// ---------------------------------------------------------------------------
// «Peticiones» (src-tauri/src/requests.rs): the request site, signed in with
// this worker's coordinator token. Finished uploads are reported by the worker.

/** «approved» («Aceptada») only from a request site before 2026-12-19. */
/** «check_id» («Revisar id»): Reborn has the catalog's file under another TMDB id. */
export type RequestStatus = "pending" | "approved" | "in_progress" | "check_id" | "rejected" | "done";
export interface RequestItem {
  id: number;
  type: "movie" | "series";
  tmdb_id: number;
  /** `null` = the whole series (or a film). */
  season: number | null;
  /** `null` = the whole season. */
  episode: number | null;
  status: RequestStatus;
  votes: number;
  title: string | null;
  year: number | null;
  poster: string | null;
  note: string | null;
  handled_by: string | null;
  source: string | null;
  /** «En curso» with this worker. */
  mine: boolean;
  created_at: number;
  updated_at: number;
}
export interface RequestQuery {
  status?: "open" | "in_progress" | "check_id" | "done";
  kind?: "movie" | "series";
  q?: string;
  tmdb?: number[];
  offset?: number;
}
export interface TitleGroup {
  type: "movie" | "series";
  tmdb_id: number;
  title: string | null;
  year: number | null;
  poster: string | null;
  votes: number;
  /** By season and episode. */
  requests: RequestItem[];
}
export interface TitleQuery {
  status?: "open" | "in_progress" | "check_id" | "done";
  kind?: "movie" | "series";
  q?: string;
  offset?: number;
}
export interface TitleSheet {
  title?: string | null;
  original_title?: string | null;
  year?: number | null;
  poster?: string | null;
  backdrop?: string | null;
  overview?: string | null;
  tagline?: string | null;
  genres: string[];
  rating?: number | null;
  runtime?: number | null;
  status?: string | null;
  imdb_id?: string | null;
  seasons: { season: number; name: string | null; episodes: number; air_date?: string | null }[];
}
export type TitleDetail = TitleGroup & { info: TitleSheet | null };
/** A season's episodes, and which of them Reborn has (null: it cannot tell). */
export interface SeasonEpisodes {
  episodes: EpisodeName[];
  have: number[] | null;
}

export interface EpisodeName {
  episode: number;
  name: string | null;
  air_date?: string | null;
}
export const requests = {
  me: () => call<{ label: string; uploader: boolean }>("rq_me"),
  titles: (query: TitleQuery) => call<{ total: number; items: TitleGroup[] }>("rq_titles", { query: { offset: 0, ...query } }),
  title: (kind: "movie" | "series", tmdbId: number) => call<TitleDetail>("rq_title", { kind, tmdbId }),
  episodes: (tmdbId: number, season: number) => call<SeasonEpisodes>("rq_episodes", { tmdbId, season }),
  /** `episodes`: single episodes of series `tmdbId` asked for whole (each becomes its own request). */
  setStatusMany: (ids: number[], status: "in_progress" | "pending" | "done" | "check_id", whole?: { tmdbId: number; episodes: { season: number; episode: number }[] }) =>
    call<{ changed: number[]; skipped: number[] }>("rq_set_status_many", { ids, status, tmdbId: whole?.tmdbId ?? null, episodes: whole?.episodes ?? null }),
  list: (query: RequestQuery) => call<{ total: number; items: RequestItem[] }>("rq_list", { query: { tmdb: [], offset: 0, ...query } }),
  setStatus: (id: number, status: "in_progress" | "pending" | "done") => call<null>("rq_set_status", { id, status }),
};

// «Reportes»: what does not work, on the same site. A report names a version
// from Reborn's catalog (searched through the site) or has no title.

export type ReportReason = "unavailable" | "wrong" | "advert" | "audio" | "subtitles" | "quality" | "other";
export const REPORT_REASONS: ReportReason[] = ["unavailable", "wrong", "advert", "audio", "subtitles", "quality", "other"];
export type ReportStatus = "open" | "in_review" | "resolved" | "dismissed";
/** One version in Reborn's catalog. */
export interface CatalogRelease {
  id: string;
  /** Release name. */
  name: string;
  kind: "movie" | "series";
  tmdb_id: number | null;
  season: number | null;
  /** `null` with a season: a season pack. */
  episode: number | null;
  show: string | null;
  year: number | null;
  size: number;
  resolution: string | null;
  language: string | null;
}
export interface ReportItem {
  id: number;
  /** `null`: a report with no title. */
  type: "movie" | "series" | null;
  tmdb_id: number | null;
  season: number | null;
  episode: number | null;
  reason: ReportReason;
  release: string | null;
  release_id: string | null;
  detail: string | null;
  status: ReportStatus;
  votes: number;
  nick: string | null;
  /** The title, or what a report with no title is about. */
  title: string | null;
  year: number | null;
  poster: string | null;
  /** The answer of whoever handled it. */
  note: string | null;
  handled_by: string | null;
  /** «En revisión» with this worker. */
  mine: boolean;
  created_at: number;
  updated_at: number;
}
export interface ReportQuery {
  status?: "active" | "resolved" | "dismissed";
  kind?: "movie" | "series";
  q?: string;
  offset?: number;
}
export type NewReport =
  | { release_id: string; reason: ReportReason; detail?: string; nick?: string }
  | { untitled: true; subject?: string; reason: ReportReason; detail: string; nick?: string };
export interface ReportOutcome {
  report: ReportItem;
  created: boolean;
  counted: boolean;
}
export const reports = {
  catalog: (q: string, kind?: "movie" | "series") => call<{ items: CatalogRelease[] }>("rq_catalog", { q, kind: kind ?? null }),
  list: (query: ReportQuery) => call<{ total: number; items: ReportItem[] }>("rq_reports", { query: { offset: 0, ...query } }),
  send: (report: NewReport) => call<ReportOutcome>("rq_report", { report }),
  /** «A mí también». */
  vote: (id: number) => call<ReportOutcome>("rq_report_vote", { id }),
  setStatus: (id: number, status: ReportStatus, note?: string) => call<null>("rq_report_status", { id, status, note: note ?? null }),
};

/** True when uploading this identified item answers (part of) the request. */
export function answersRequest(r: RequestItem, it: { kind: MediaKind; tmdb: number; season: number; episodes: number[] }): boolean {
  if (r.tmdb_id !== it.tmdb) return false;
  if (it.kind === "movie") return r.type === "movie";
  if (r.type !== "series") return false;
  if (r.season === null) return true;
  if (r.season !== it.season) return false;
  return r.episode === null || it.episodes.length === 0 || it.episodes.includes(r.episode);
}

/**
 * Files or folders dragged from the OS onto the window (Tauri's native
 * drag-drop: the webview gets real paths, which HTML5 `drop` never exposes).
 * `hover` reports whether something is being dragged over the window.
 * Returns the unsubscribe function; a no-op in the browser build.
 */
export function onFileDrop(handlers: { hover: (over: boolean) => void; drop: (paths: string[]) => void; unavailable?: () => void }): () => void {
  if (isWeb()) return () => {};
  let unlisten: (() => void) | null = null;
  let cancelled = false;
  void import("@tauri-apps/api/webview").then(({ getCurrentWebview }) =>
    getCurrentWebview()
      .onDragDropEvent((e) => {
        const p = e.payload;
        if (p.type === "enter" || p.type === "over") handlers.hover(true);
        else if (p.type === "leave") handlers.hover(false);
        else if (p.type === "drop") {
          handlers.hover(false);
          if (p.paths.length) handlers.drop(p.paths);
        }
      })
      .then((u) => (cancelled ? u() : (unlisten = u))),
  ).catch(() => {
    if (!cancelled) handlers.unavailable?.();
  });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}

/** A request for paths on the server, answered by `ServerPicker` (web). */
export interface ServerPick { directory: boolean; multiple: boolean; extensions?: string[]; resolve: (paths: string[] | null) => void }
export const serverPickEvent = "reborn:server-pick";

/** Native file/folder picker (tauri-plugin-dialog); in the web interface,
 * a browser of the server's upload folders. `null` = cancelled. */
export async function pickPaths(directory: boolean, multiple = true, extensions?: string[]): Promise<string[] | null> {
  if (webUi()) {
    return new Promise((resolve) => {
      const detail: ServerPick = { directory, multiple, extensions, resolve };
      // nobody listening (no picker mounted): cancelled
      if (window.dispatchEvent(new CustomEvent(serverPickEvent, { detail, cancelable: true }))) resolve(null);
    });
  }
  const filters = extensions ? [{ name: extensions.join(", "), extensions }] : undefined;
  const r = await invoke<string | string[] | null>("plugin:dialog|open", { options: { directory, multiple, recursive: directory, filters } });
  if (r == null) return null;
  return Array.isArray(r) ? r : [r];
}
