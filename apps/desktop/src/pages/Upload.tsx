// «Subir»: pick files or folders, identify them like the media renamer does
// (TMDB / TheTVDB) and upload them to your own Usenet account with those
// normalized names. Publication is the same as every other job (random
// names, sanitized containers, PAR2); the private manifest stays in the
// output folder. Pending publications can be sent again from the history.
// When joined, supported metadata is shared after duplicate checking.
// Items may also come from a direct link, AllDebrid or an NZB. Their files are
// streamed to Usenet while uploading, never downloaded to disk.
import { AlertTriangle, Archive, ArrowRight, Check, CheckCircle2, ChevronDown, Clapperboard, Clock, Copy, FilePlus2, FolderPlus, Hand, KeyRound, Laptop, Link2, Newspaper, Pause, Play, Power, Puzzle, RotateCcw, Send, Server, Sparkles, Trash2, Tv, UploadCloud, X, Loader2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button, Notice, ProgressBar, Section } from "../components/ui";
import type { FixTarget } from "../lib/errors";
import { answersRequest, formatBytes, formatSpeed, ipc, isWeb, onFileDrop, pickPaths, requests, webUi, roleUploads, uploadRenamer as api, uploads, type AfterAction, type AfterPlan, type AfterScope, type LocalUpload, type LocalUploadState, type Overview, type ArchiveKind, type DirectDownloadProgress, type RemoteAddReport, type RemoteOrigin, type RenameItem, type RenamerState, type RequestItem, type ScanMode, type StremioKind, type TgFileRef, type UsenetProfile } from "../lib/ipc";
import { cx, errorText, ItemSheet, matchLine, StatusBadge, techLine, useProblem } from "./MediaRenamer";
import UploadAddons from "./UploadAddons";
import TelegramSearch from "../components/TelegramSearch";
import { connect as connectBrowser, holdFiles } from "../lib/browserSource";
import { CatalogDetails, HistoryReviewLabel, catalogKey, catalogResult, fetchCatalog, useCatalog, usePublicationReviews, type CatalogCheck } from "./UploadCatalog";

const ACCOUNT_KEY = "reborn.upload.account";

/** Accounts that post (same inference as the backend for old configs). */
function uploadAccounts(c: { usenet_profiles: UsenetProfile[]; active_usenet_profile: string | null }): UsenetProfile[] {
  return c.usenet_profiles.filter((p) => p.enabled !== false && (p.role ? roleUploads(p.role) : p.name === c.active_usenet_profile));
}

const uploadTone: Record<LocalUploadState, string> = {
  queued: "bg-field text-muted ring-line",
  running: "bg-violet-50 text-violet-700 ring-violet-200 dark:bg-violet-950/40 dark:text-violet-300 dark:ring-violet-900/60",
  done: "bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:ring-emerald-900/60",
  failed: "bg-red-50 text-red-700 ring-red-200 dark:bg-red-950/40 dark:text-red-300 dark:ring-red-900/60",
  cancelled: "bg-field text-muted ring-line",
  duplicate: "bg-amber-50 text-amber-800 ring-amber-200 dark:bg-amber-950/40 dark:text-amber-300 dark:ring-amber-900/60",
};

const isNzb = (p: string) => /\.nzb$/i.test(p);

function Source({ tint, icon, title, hint, loading, disabled, expanded, onClick }: { tint: string; icon: ReactNode; title: string; hint?: string; loading?: boolean; disabled?: boolean; expanded?: boolean; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} disabled={disabled} aria-expanded={expanded} className={"flex flex-col items-start gap-3 rounded-2xl border bg-card p-4 text-left shadow-card transition-colors hover:border-violet-500 disabled:opacity-50 " + (expanded ? "border-violet-500" : "border-line")}>
      <span className={`flex h-10 w-10 items-center justify-center rounded-xl ${tint}`}>{loading ? <Loader2 size={18} className="animate-spin" /> : icon}</span>
      <span>
        <span className="block text-sm font-bold">{title}</span>
        {hint && <span className="block text-xs text-muted">{hint}</span>}
      </span>
    </button>
  );
}

/** Where an item or upload is streamed from. Archives on
 * this computer show only their {@link ArchiveBadge}. */
function OriginBadge({ origin }: { origin: RemoteOrigin }) {
  const { t } = useTranslation();
  if (origin === "disk") return null;
  return (
    <span title={t(`upload.remote.originTitle.${origin}`)} className="inline-flex shrink-0 items-center gap-1 rounded-full bg-sky-50 px-2 py-0.5 text-[11px] font-medium text-sky-700 ring-1 ring-sky-200 dark:bg-sky-950/40 dark:text-sky-300 dark:ring-sky-900/60">
      {origin === "nzb" ? <Newspaper size={11} /> : origin === "telegram" ? <Send size={11} /> : origin === "browser" ? <Laptop size={11} /> : <Link2 size={11} />}
      {t(`upload.remote.origin.${origin}`)}
    </span>
  );
}

/** A file read from inside a .rar set or joined from .001 pieces. */
function ArchiveBadge({ kind }: { kind: ArchiveKind }) {
  const { t } = useTranslation();
  return (
    <span title={t(`upload.remote.archiveTitle.${kind}`)} className="inline-flex shrink-0 items-center gap-1 rounded-full bg-stone-100 px-2 py-0.5 text-[11px] font-medium text-stone-700 ring-1 ring-stone-200 dark:bg-stone-800/60 dark:text-stone-300 dark:ring-stone-700">
      <Archive size={11} />
      {t(`upload.remote.archive.${kind}`)}
    </span>
  );
}

/** Encrypted archives whose password is asked for: how to add them again. */
interface Locked {
  label: string;
  count: number;
  retry: (password: string) => Promise<RemoteAddReport>;
  autoUpload?: DownloadUpload;
}

interface DownloadUpload {
  account: string | null;
  path?: string;
}

interface UploadConfirmation {
  items: RenameItem[];
  account: string | null;
  scope: string;
  checks: Map<string, CatalogCheck> | null;
}

/** Accounts, coordinator and metadata keys live in the global settings. */
export default function Upload({ ov, onSettings, onChanged, settingsVersion = 0, onRenamer }: { ov: Overview; onSettings: (focus: FixTarget) => void; onChanged?: () => void; settingsVersion?: number; onRenamer?: () => void }) {
  const { t } = useTranslation();
  const problem = useProblem();
  const [st, setSt] = useState<RenamerState | null>(null);
  const [mode, setMode] = useState<ScanMode>("auto");
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [editLanguages, setEditLanguages] = useState(false);
  const [replaceLanguages, setReplaceLanguages] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<{ tone: "good" | "bad" | "info"; text: string } | null>(null);
  const [importWarning, setImportWarning] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState<number | null>(null);
  const [dropBlocked, setDropBlocked] = useState(false);
  const importing = useRef(false);
  const [openId, setOpenId] = useState<number | null>(null);
  const [pendingConfirm, setConfirm] = useState<UploadConfirmation | null>(null);
  const [list, setList] = useState<LocalUpload[]>([]);
  const [accounts, setAccounts] = useState<UsenetProfile[]>([]);
  // "" = every upload account (like Collaborate)
  const [account, setAccount] = useState<string>(() => localStorage.getItem(ACCOUNT_KEY) ?? "");
  // Links being typed (the field shows while `linkOpen`)
  const [linkOpen, setLinkOpen] = useState(false);
  const [addonsOpen, setAddonsOpen] = useState(false);
  const [link, setLink] = useState("");
  const [directDownload, setDirectDownload] = useState<{ links: string; mode: ScanMode; direct: boolean; archive7z: boolean } | null>(null);
  const [activeDownload, setActiveDownload] = useState<{ id: string; archive7z: boolean; progress?: DirectDownloadProgress; cancelling?: boolean } | null>(null);
  const hasAllDebrid = ov.alldebrid_configured ?? ov.upload_from_link ?? false;
  const [preferDirect, setPreferDirect] = useState(false);
  const directLink = !hasAllDebrid || preferDirect;
  // encrypted archives waiting for their password
  const [locked, setLocked] = useState<Locked | null>(null);
  const [password, setPassword] = useState("");
  const [telegramOpen, setTelegramOpen] = useState(false);
  const nzbInput = useRef<HTMLInputElement>(null);
  // web interface: files of this computer, read by the server through this tab
  const fileInput = useRef<HTMLInputElement>(null);
  const folderInput = useRef<HTMLInputElement>(null);
  const againInput = useRef<HTMLInputElement>(null);
  const [waiting, setWaiting] = useState<{ name: string; size: number; fingerprint: string }[]>([]);
  async function onLocalChosen(chosen: FileList | null) {
    const picked = Array.from(chosen ?? []);
    if (!picked.length) return;
    setBusy("hashing");
    try {
      const refs = await holdFiles(picked);
      await addRemote("browser", () => uploads.addBrowser(refs, mode), { retry: (pw) => uploads.addBrowser(refs, mode, pw) });
    } finally {
      setBusy(null);
      if (fileInput.current) fileInput.current.value = "";
      if (folderInput.current) folderInput.current.value = "";
    }
  }
  async function onChosenAgain(chosen: FileList | null) {
    const picked = Array.from(chosen ?? []);
    if (againInput.current) againInput.current.value = "";
    if (!picked.length) return;
    setBusy("hashing");
    try {
      const refs = await holdFiles(picked);
      const found = refs.some((r) => waiting.some((w) => w.fingerprint === r.fingerprint));
      setMessage({ tone: found ? "good" : "bad", text: t(found ? "browserSource.resumed" : "browserSource.notTheSame") });
    } finally {
      setBusy(null);
    }
  }
  // closing the tab stops the uploads read through it
  const readingHere = webUi() && list.some((u) => u.origin === "browser" && (u.state === "queued" || u.state === "running"));
  useEffect(() => {
    if (!readingHere) return;
    const warn = (e: BeforeUnloadEvent) => { e.preventDefault(); e.returnValue = t("browserSource.leave"); };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [readingHere, t]);
  useEffect(() => {
    if (!webUi()) return;
    void connectBrowser();
    const check = () => uploads.browserStatus().then((s) => setWaiting(s.waiting)).catch(() => {});
    check();
    const i = setInterval(check, 3000);
    return () => clearInterval(i);
  }, []);
  async function onNzbChosen(files: FileList | null) {
    for (const file of Array.from(files ?? [])) await addRemote("nzb", () => uploads.addNzbUpload(file, mode));
    if (nzbInput.current) nzbInput.current.value = "";
  }

  useEffect(() => {
    ipc.getConfig().then((c) => setAccounts(uploadAccounts(c))).catch(() => {});
  }, [settingsVersion, ov.destination_configured]);
  // a saved choice that no longer exists falls back to every account
  const chosen = accounts.some((a) => a.name === account) ? account : "";
  function chooseAccount(name: string) {
    setAccount(name);
    localStorage.setItem(ACCOUNT_KEY, name);
  }

  // reloaded when the global settings close (the keys may have changed)
  useEffect(() => {
    api.state().then(setSt).catch((e) => setMessage({ tone: "bad", text: errorText(e) }));
  }, [settingsVersion]);

  // live progress: fast while something uploads, slow otherwise
  const active = list.some((u) => u.state === "queued" || u.state === "running");
  const refreshList = useCallback(() => uploads.list().then(setList).catch(() => {}), []);
  useEffect(() => {
    refreshList();
    const i = setInterval(refreshList, active ? 1000 : 4000);
    return () => clearInterval(i);
  }, [active, refreshList]);

  const run = useCallback(
    async (label: string, f: () => Promise<RenamerState | void>) => {
      setBusy(label);
      setMessage(null);
      setImportWarning(null);
      setDropBlocked(false);
      setConfirm(null);
      try {
        const s = await f();
        if (s) setSt(s);
      } catch (e) {
        setMessage({ tone: "bad", text: problem(errorText(e)) ?? errorText(e) });
      } finally {
        setBusy(null);
      }
    },
    [problem],
  );

  const items = useMemo(() => st?.items ?? [], [st]);
  const coordinatorScope = ov.coordinator_joined ? JSON.stringify([ov.coordinator_url, settingsVersion]) : "";
  const catalog = useCatalog(items.map((item) => item.catalog_identity), coordinatorScope);
  const confirm = pendingConfirm?.scope === coordinatorScope ? pendingConfirm : null;
  const withoutMatches = confirm?.items.filter((item) => {
    const check = catalogResult(item.catalog_identity, confirm.checks, !!coordinatorScope);
    return check.status === "found" && !check.page.versions.length;
  }) ?? [];
  const withoutMatchIds = new Set(withoutMatches.map(({ id }) => id));
  const hasMatches = confirm?.items.some((item) => {
    const check = catalogResult(item.catalog_identity, confirm.checks, !!coordinatorScope);
    return check.status === "found" && check.page.versions.length;
  });
  const readyIds = items.filter((i) => i.status === "ready").map((i) => i.id);
  const uploadItems = items.filter((item) => item.status === "ready" && selected.has(item.id));
  const waitingForCatalog = (item: RenameItem) => catalogResult(item.catalog_identity, catalog, !!coordinatorScope).status === "checking";
  const missingLanguages = items.filter((item) => item.audio_languages.length === 0);
  const languageTargets = (replaceLanguages ? items : missingLanguages).filter((item) => selected.has(item.id));
  const open = items.find((i) => i.id === openId) ?? null;

  useEffect(() => {
    setSelected((s) => new Set([...s].filter((id) => items.some((i) => i.id === id))));
  }, [items]);

  // Open requests on the request site for the identified titles (TMDB ids).
  // Without access to the site (not joined, no nick…) there are simply none.
  const [openRequests, setOpenRequests] = useState<RequestItem[]>([]);
  const tmdbKey = useMemo(
    () => [...new Set(items.map((i) => Number(i.chosen?.tmdb_id)).filter((n) => Number.isInteger(n) && n > 0))].sort((a, b) => a - b).join(","),
    [items],
  );
  useEffect(() => {
    if (!tmdbKey) {
      setOpenRequests([]);
      return;
    }
    let alive = true;
    requests
      .list({ status: "open", tmdb: tmdbKey.split(",").map(Number) })
      .then((p) => alive && setOpenRequests(p.items))
      .catch(() => alive && setOpenRequests([]));
    return () => {
      alive = false;
    };
  }, [tmdbKey]);
  const requestsFor = useCallback(
    (it: RenameItem) => {
      const tmdb = Number(it.chosen?.tmdb_id);
      if (!Number.isInteger(tmdb) || tmdb <= 0) return [];
      return openRequests.filter((r) => answersRequest(r, { kind: it.kind, tmdb, season: it.season, episodes: it.episodes }));
    },
    [openRequests],
  );

  async function add(directory: boolean) {
    // web interface: the computer of this browser (the server's folders have their own button)
    if (webUi()) { (directory ? folderInput : fileInput).current?.click(); return; }
    try {
      const paths = await pickPaths(directory);
      if (paths?.length) await addPaths(paths);
    } catch (e) {
      setMessage({ tone: "bad", text: problem(errorText(e)) ?? errorText(e) });
    }
  }

  async function addPaths(paths: string[]) {
    if (importing.current || busy) {
      setDropBlocked(true);
      return;
    }
    importing.current = true;
    setConfirm(null);
    setDropBlocked(false);
    setImportWarning(null);
    setMessage(null);
    try {
      // NZBs selected directly are read from Usenet. Scan the rest on disk.
      const nzbs = ov.upload_from_nzb ? paths.filter(isNzb) : [];
      const rest = paths.filter((p) => !nzbs.includes(p));
      if (nzbs.length) await addRemote("nzb", () => uploads.addNzb(nzbs, mode));
      if (!rest.length) return;

      setBusy("scan");
      const state = await api.scan(rest, mode);
      setSt(state);
      const notices: string[] = [];
      const report = state.scan;
      if (report?.unreadable) notices.push(t("upload.importUnreadable", { count: report.unreadable }));
      if (report?.limited) notices.push(t("upload.importLimited"));
      const ids = state.items.filter((i) => !i.chosen).map((i) => i.id);
      if (ids.length && (state.keys.tmdb || state.keys.tvdb)) {
        setBusy("identify");
        try {
          setSt(await api.identify(ids));
        } catch (e) {
          notices.push(problem(errorText(e)) ?? errorText(e));
        }
      }
      setImportWarning(notices.join(" ") || null);

      // Videos inside .rar sets and .001 pieces are read without extracting.
      await addRemote("scan", () => uploads.addArchives(rest, mode), {
        quiet: true,
        emptyText: report && !report.added && !notices.length && !nzbs.length
          ? t(report.found_video ? "upload.importNoNew" : "upload.importEmpty")
          : undefined,
        retry: (pw) => uploads.addArchives(rest, mode, pw),
      });
    } catch (e) {
      setMessage({ tone: "bad", text: problem(errorText(e)) ?? errorText(e) });
    } finally {
      importing.current = false;
      setBusy(null);
    }
  }

  /** Adds an AllDebrid link, NZBs or archives, then identifies what was
   * added. `quiet`: say nothing when there was nothing to add. `retry`
   * adds again with the password of encrypted archives. */
  async function addRemote(
    label: string,
    f: () => Promise<RemoteAddReport>,
    opts: { quiet?: boolean; emptyText?: string; retry?: (password: string) => Promise<RemoteAddReport>; onDownloadRequired?: (archive7z: boolean) => void; mode?: ScanMode; busyLabel?: string; autoUpload?: DownloadUpload } = {},
  ): Promise<boolean> {
    setBusy(opts.busyLabel ?? label);
    if (!opts.quiet) {
      setConfirm(null);
      setMessage(null);
      setImportWarning(null);
      setDropBlocked(false);
    }
    try {
      const r = await f();
      let retryFn = opts.retry;
      if (r.downloaded_path) {
        const downloadedPath = r.downloaded_path;
        retryFn = (pw) => uploads.addArchives([downloadedPath], opts.mode ?? mode, pw);
      }
      setSt(r.state);
      const lockedCount = r.locked ?? 0;
      const savedPath = r.downloaded_path ?? opts.autoUpload?.path;
      const retryUpload = opts.autoUpload && savedPath ? { account: opts.autoUpload.account, path: savedPath } : undefined;
      setLocked(lockedCount && retryFn ? { label, count: lockedCount, retry: retryFn, autoUpload: retryUpload } : null);
      const skipped = r.skipped ?? [];
      const incomplete = r.incomplete ?? [];
      let hasWarnings = !!(r.archives || lockedCount || skipped.length || incomplete.length);
      if (opts.quiet && !r.added && !hasWarnings) {
        if (opts.emptyText) setMessage({ tone: "info", text: opts.emptyText });
        return false;
      }
      const text = [r.added ? t("upload.remote.added", { n: r.added }) : t("upload.remote.nothing")];
      if (r.archives) text.push(t("upload.remote.archives", { n: r.archives }));
      if (lockedCount) text.push(t(retryFn ? "upload.remote.lockedAsk" : "upload.remote.locked", { n: lockedCount }));
      if (skipped.length) text.push(t("upload.remote.skipped", { n: skipped.length, names: skipped.join(", ") }));
      if (incomplete.length) text.push(t(label === "link" ? "upload.remote.incompleteLink" : "upload.remote.incomplete", { names: incomplete.join(", ") }));
      if (savedPath) text.push(t("upload.remote.savedLocation", { path: savedPath }));
      setMessage({ tone: !r.added ? "bad" : hasWarnings ? "info" : "good", text: text.join(" ") });
      const autoIds = new Set(opts.autoUpload?.path ? r.added_ids : r.downloaded_ids);
      let state = r.state;
      const identifyIds = state.items.filter((i) => !i.chosen && (!opts.autoUpload || autoIds.has(i.id))).map((i) => i.id);
      if (r.added && identifyIds.length && (state.keys.tmdb || state.keys.tvdb)) {
        setBusy("identify");
        try {
          state = await api.identify(identifyIds);
          setSt(state);
        } catch (e) {
          if (!opts.autoUpload) throw e;
          text.push(problem(errorText(e)) ?? errorText(e));
          hasWarnings = true;
        }
      }

      if (opts.autoUpload && autoIds.size) {
        const ready = state.items.filter((item) => autoIds.has(item.id) && item.status === "ready");
        const pending = autoIds.size - ready.length;
        if (pending) {
          text.push(t("upload.remote.autoPending", { count: pending }));
          hasWarnings = true;
        }
        if (ready.length) {
          // The user explicitly chose to upload after downloading.
          setBusy("upload");
          try {
            const queued = await queueUpload(ready.map((item) => item.id), ready, opts.autoUpload.account);
            setSt(queued.state);
            if (queued.started.length) text.push(t("upload.remote.autoQueued", { count: queued.started.length }));
            if (queued.failed.length) {
              text.push(t("upload.remote.autoFailed", { count: queued.failed.length }), ...uploadProblems(queued.failed));
              hasWarnings = true;
            }
          } catch (e) {
            text.push(t("upload.remote.autoFailed", { count: ready.length }), problem(errorText(e)) ?? errorText(e));
            hasWarnings = true;
          }
        }
        setMessage({ tone: hasWarnings ? "info" : "good", text: text.join(" ") });
      }
      return r.added > 0 && !incomplete.length;
    } catch (e) {
      // an unknown error (AllDebrid, Usenet) is shown as it came
      const raw = errorText(e);
      if (raw === "addon_selection_invalid") {
        setMessage({ tone: "bad", text: t("upload.addons.problem.addon_selection_invalid") });
        return false;
      }
      if (raw === "download_cancelled") {
        setMessage({ tone: "info", text: t("upload.remote.downloadCancelled") });
        return false;
      }
      if (opts.onDownloadRequired && (raw === "direct_ranges_required" || raw === "archive_7z_download_required")) {
        opts.onDownloadRequired(raw === "archive_7z_download_required");
        return false;
      }
      if (raw.startsWith("telegram_")) {
        setMessage({ tone: "bad", text: t(`telegram.err.${raw}`, { defaultValue: t("telegram.err.telegram_error") }) });
        return false;
      }
      const known = problem(raw);
      setMessage({ tone: "bad", text: !known || known === t("renamer.problem.generic") ? `${t("renamer.problem.generic")} ${raw}` : known });
      return false;
    } finally {
      setBusy(null);
    }
  }

  async function submitLink() {
    const value = link.trim();
    if (busy || directDownload || !value) return;
    const addLink = (pw?: string) => uploads.addLink(value, mode, pw, directLink);
    if (await addRemote("link", addLink, {
      retry: addLink,
      onDownloadRequired: (archive7z) => setDirectDownload({ links: value, mode, direct: directLink, archive7z }),
    })) {
      setLink("");
      setLinkOpen(false);
    }
  }

  function addAddonStream(streamId: number, kind: StremioKind) {
    const addonMode = kind === "series" ? "tv" : "movies";
    return addRemote("addon", () => uploads.addAddonStream(streamId, mode === "auto" ? addonMode : mode));
  }

  async function allowFullDirectDownload(auto: boolean) {
    if (!directDownload || busy || (auto && !ov.destination_configured)) return;
    const submitted = directDownload;
    const id = crypto.randomUUID();
    setDirectDownload(null);
    setActiveDownload({ id, archive7z: submitted.archive7z });
    const ok = await addRemote("link", async () => {
      try {
        return await uploads.addLink(submitted.links, submitted.mode, undefined, submitted.direct, true, {
          id,
          onProgress: (progress) => setActiveDownload((active) => active?.id === id ? { ...active, progress } : active),
        });
      } finally {
        setActiveDownload((active) => active?.id === id ? null : active);
      }
    }, {
      retry: (pw) => uploads.addLink(submitted.links, submitted.mode, pw, submitted.direct),
      mode: submitted.mode,
      busyLabel: "downloading",
      autoUpload: auto ? { account: chosen || null } : undefined,
    });
    if (ok) {
      setLink("");
      setLinkOpen(false);
    }
  }

  async function cancelDownload() {
    if (!activeDownload || activeDownload.cancelling) return;
    const { id } = activeDownload;
    setActiveDownload((active) => active?.id === id ? { ...active, cancelling: true } : active);
    try {
      const accepted = await uploads.cancelDownload(id);
      if (!accepted) {
        setActiveDownload((active) => active?.id === id ? { ...active, cancelling: false } : active);
      }
    } catch (e) {
      setActiveDownload((active) => active?.id === id ? { ...active, cancelling: false } : active);
      setMessage({ tone: "bad", text: problem(errorText(e)) ?? errorText(e) });
    }
  }

  async function unlock() {
    if (busy || !locked || !password) return;
    const { label, retry, autoUpload } = locked;
    setPassword("");
    if ((await addRemote(label, () => retry(password), { retry, autoUpload })) && label === "link") {
      setLink("");
      setLinkOpen(false);
    }
  }

  async function addTelegramFiles(files: TgFileRef[]) {
    await addRemote("telegram", () => uploads.addTelegram(files, mode), {
      retry: (pw) => uploads.addTelegram(files, mode, pw),
    });
  }

  async function addNzbFiles() {
    // web interface: the NZB comes from this browser's computer
    if (webUi()) { nzbInput.current?.click(); return; }
    const paths = await pickPaths(false, true, ["nzb"]).catch(() => null);
    if (paths?.length) await addRemote("nzb", () => uploads.addNzb(paths, mode));
  }

  async function queueUpload(ids: number[], candidates: RenameItem[], account: string | null) {
    // requests these uploads answer, taken («En curso») once they are queued
    const selected = new Set(ids);
    const answered = new Map(candidates.filter((item) => selected.has(item.id)).map((item) => [item.id, requestsFor(item)]));
    const r = await uploads.start(ids, account);
    const take = new Set(r.started.flatMap((id) => answered.get(id) ?? []).filter((q) => q.status !== "in_progress").map((q) => q.id));
    await Promise.all([...take].map((id) => requests.setStatus(id, "in_progress").catch(() => {})));
    await refreshList();
    return r;
  }

  const uploadProblems = (failed: [number, string][]) =>
    [...new Set(failed.map(([, code]) => problem(code) ?? code))];

  function confirmUpload(files: RenameItem[], accountChoice: string | null, retry = false) {
    const confirmation = { items: files, account: accountChoice, scope: coordinatorScope, checks: retry ? null : catalog ?? new Map<string, CatalogCheck>() };
    setConfirm(confirmation);
    if (retry) {
      void fetchCatalog(files.map((item) => item.catalog_identity)).then((checks) => {
        setConfirm((current) => current === confirmation ? { ...confirmation, checks } : current);
      });
    }
  }

  async function doUpload(files: RenameItem[], accountChoice: string | null) {
    await run("upload", async () => {
      const r = await queueUpload(files.map(({ id }) => id), files, accountChoice);
      setMessage(
        r.failed.length
          ? { tone: "bad", text: `${t("upload.started", { n: r.started.length })} ${t("upload.notStarted", { n: r.failed.length })}: ${uploadProblems(r.failed).join(" · ")}` }
          : { tone: "good", text: t("upload.started", { n: r.started.length }) },
      );
      setSelected((previous) => new Set([...previous].filter((id) => !r.started.includes(id))));
      return r.state;
    });
  }

  /** Opens the main video of `it` to watch it before uploading (VLC or the
   * default app; a new tab in the web interface). */
  async function preview(it: RenameItem) {
    setPreviewing(it.id);
    setMessage({ tone: "info", text: t("upload.preview.opening") });
    try {
      const r = await uploads.preview(it.id);
      const text = r.player === "browser"
        ? t("upload.preview.browser", { url: r.url })
        : [t(`upload.preview.${r.player}`, { defaultValue: t("upload.preview.default") }), r.player === "default" && r.url ? t("upload.preview.stream", { url: r.url }) : ""].filter(Boolean).join(" ");
      setMessage({ tone: r.player === "default" || r.player === "browser" ? "info" : "good", text });
    } catch (e) {
      const raw = errorText(e);
      setMessage({ tone: "bad", text: raw === "preview_unavailable" ? t("upload.preview.unavailable") : t("upload.preview.failed", { error: problem(raw) ?? raw }) });
    } finally {
      setPreviewing(null);
    }
  }

  // Files or folders dragged from Finder/Explorer use the same path as the picker.
  const [dragging, setDragging] = useState(false);
  const [dropUnavailable, setDropUnavailable] = useState(false);
  const dropRef = useRef<(paths: string[]) => void>(() => {});
  dropRef.current = (paths) => void addPaths(paths);
  useEffect(() => onFileDrop({ hover: setDragging, drop: (p) => dropRef.current(p), unavailable: () => setDropUnavailable(true) }), []);

  if (!st) return null;
  const noKeys = !st.keys.tmdb && !st.keys.tvdb;
  const noAccount = !ov.destination_configured;

  return (
    <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 px-4 pt-5 pb-8 sm:px-6">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="text-2xl font-bold tracking-tight">{t("upload.title")}</h1>
          <p className="text-[13px] text-muted">{t("upload.subtitle")}</p>
        </div>
        <div className="flex flex-wrap items-center gap-3">
        {accounts.length > 0 && (
          <label className="flex items-center gap-2 text-[13px] text-muted">
            <Server size={15} className="shrink-0" />
            {t("upload.postWith")}
            <select
              value={chosen}
              onChange={(e) => chooseAccount(e.target.value)}
              className="h-9 max-w-64 rounded-xl border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none"
            >
              {accounts.length > 1 && <option value="">{t("upload.allAccounts", { n: accounts.length })}</option>}
              {accounts.map((a) => (
                <option key={a.name} value={a.name}>
                  {a.name} · {a.host}
                </option>
              ))}
            </select>
          </label>
        )}
        {onRenamer && <Button variant="secondary" onClick={onRenamer}>{t("upload.renameOnly")}</Button>}
        </div>
      </header>

      {noAccount && (
        <Notice tone="warn" action={<Button variant="secondary" className="h-8 px-3 text-xs" icon={<Server size={14} />} onClick={() => onSettings("destination")}>{t("upload.account")}</Button>}>
          {t("upload.noAccount")}
        </Notice>
      )}
      {noKeys && (
        <Notice tone="warn" action={<Button variant="secondary" className="h-8 px-3 text-xs" icon={<KeyRound size={14} />} onClick={() => onSettings("metadata")}>{t("settings.title")}</Button>}>
          {t("upload.noKeys")}
        </Notice>
      )}
      {message && <Notice tone={message.tone}>{message.text}</Notice>}
      {importWarning && <Notice tone="warn">{importWarning}</Notice>}
      {dropBlocked && <Notice tone="warn">{t("upload.importBusy")}</Notice>}
      {dropUnavailable && <Notice tone="warn">{t("upload.importDropUnavailable")}</Notice>}

      {activeDownload && (
        <DownloadProgress
          progress={activeDownload.progress}
          cancelling={activeDownload.cancelling}
          archive7z={activeDownload.archive7z}
          onCancel={() => void cancelDownload()}
        />
      )}

      {directDownload && (
        <Notice tone="warn">
          <p role="alert">{t(directDownload.archive7z ? "upload.remote.archive7zPrompt" : "upload.remote.downloadPrompt")}</p>
          {ov.coordinator_joined && <p className="mt-1 text-xs">{t("upload.catalog.downloadReview")}</p>}
          <div className="mt-2 flex flex-wrap gap-2">
            <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setDirectDownload(null)}>{t("common.cancel")}</Button>
            <Button variant="secondary" className="h-8 px-3 text-xs" disabled={!!busy} onClick={() => void allowFullDirectDownload(false)}>{t("upload.remote.downloadConfirm")}</Button>
            <Button className="h-8 px-3 text-xs" disabled={!!busy || noAccount} onClick={() => void allowFullDirectDownload(true)}>{t("upload.remote.downloadAndUpload")}</Button>
          </div>
        </Notice>
      )}

      {webUi() && <p className="text-xs text-muted">{t("browserSource.note")}</p>}
      {webUi() && waiting.length > 0 && (
        <Notice tone="info" action={<Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => againInput.current?.click()}>{t("browserSource.choose")}</Button>}>
          {t("browserSource.waiting", { names: waiting.map((w) => w.name).join(", ") })}
        </Notice>
      )}
      {webUi() && (
        <>
          <input ref={fileInput} type="file" multiple hidden onChange={(e) => onLocalChosen(e.target.files)} />
          <input ref={folderInput} type="file" multiple hidden {...{ webkitdirectory: "" }} onChange={(e) => onLocalChosen(e.target.files)} />
          <input ref={againInput} type="file" multiple hidden onChange={(e) => onChosenAgain(e.target.files)} />
        </>
      )}

      <div className="grid grid-cols-[repeat(auto-fit,minmax(9rem,1fr))] gap-3">
        <Source tint="bg-orange-500/25 text-orange-300" icon={webUi() ? <Laptop size={18} /> : <FilePlus2 size={18} />} title={t(webUi() ? "browserSource.files" : "renamer.addFiles")} hint={t("upload.sources.files")} loading={busy === "scan" || busy === "hashing"} disabled={!!busy} onClick={() => add(false)} />
        <Source tint="bg-violet-500/25 text-violet-300" icon={<FolderPlus size={18} />} title={t(webUi() ? "browserSource.folder" : "renamer.addFolder")} hint={t("upload.sources.folder")} disabled={!!busy} onClick={() => add(true)} />
        {webUi() && (
          <Source tint="bg-violet-500/25 text-violet-300" icon={<Server size={18} />} title={t("browserSource.server")} disabled={!!busy} onClick={async () => {
            const paths = await pickPaths(true).catch(() => null);
            if (paths?.length) await addPaths(paths);
          }} />
        )}
        <Source tint="bg-emerald-500/25 text-emerald-300" icon={<Link2 size={18} />} title={t("upload.remote.addLink")} hint={t("upload.sources.link")} loading={busy === "link"} disabled={!!busy} expanded={linkOpen} onClick={() => {
          setLinkOpen(!linkOpen);
          setAddonsOpen(false);
          setDirectDownload(null);
        }} />
        {ov.upload_from_nzb && (
          <Source tint="bg-purple-500/25 text-purple-300" icon={<Newspaper size={18} />} title={t("upload.remote.addNzb")} hint={t("upload.sources.nzb")} loading={busy === "nzb"} disabled={!!busy} onClick={addNzbFiles} />
        )}
        <Source tint="bg-sky-500/25 text-sky-300" icon={<Send size={18} />} title={t("telegram.search.button")} hint={t("upload.sources.telegram")} loading={busy === "telegram"} disabled={!!busy} onClick={() => setTelegramOpen(true)} />
        {!webUi() && (
          <Source tint="bg-amber-500/25 text-amber-300" icon={<Puzzle size={18} />} title={t("upload.addons.button")} hint={t("upload.sources.addons")} disabled={!!busy} expanded={addonsOpen} onClick={() => {
            setAddonsOpen(!addonsOpen);
            setLinkOpen(false);
            setDirectDownload(null);
          }} />
        )}
      </div>

      <div className="flex flex-wrap items-center gap-2 rounded-2xl border border-line bg-card p-3 shadow-card">
        {webUi() && <input ref={nzbInput} type="file" accept=".nzb" multiple hidden onChange={(e) => onNzbChosen(e.target.files)} />}
        <label className="flex items-center gap-2 text-[13px] text-muted">
          {t("renamer.mode.label")}
          <select
            value={mode}
            onChange={(e) => setMode(e.target.value as ScanMode)}
            className="h-10 rounded-xl border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none"
          >
            <option value="auto">{t("renamer.mode.auto")}</option>
            <option value="movies">{t("renamer.mode.movies")}</option>
            <option value="tv">{t("renamer.mode.tv")}</option>
          </select>
        </label>
        <div className="mx-1 h-6 w-px bg-line" />
        <Button
          variant="secondary"
          icon={<Sparkles size={16} />}
          loading={busy === "identify"}
          disabled={!!busy || !items.length}
          onClick={() => run("identify", () => api.identify(items.filter((i) => !i.chosen).map((i) => i.id)))}
        >
          {t("renamer.identify")}
        </Button>
        <Button icon={<UploadCloud size={16} />} loading={busy === "upload"} disabled={!!busy || !uploadItems.length || noAccount || uploadItems.some(waitingForCatalog)} onClick={() => confirmUpload(uploadItems, chosen || null)}>
          {uploadItems.length ? t("upload.uploadN", { n: uploadItems.length }) : t("upload.upload")}
        </Button>
        <div className="ml-auto">
          <Button variant="ghost" icon={<Trash2 size={16} />} disabled={!!busy || !items.length} onClick={() => run("clear", api.clear)}>
            {t("renamer.clear")}
          </Button>
        </div>
      </div>

      {addonsOpen && (
        <UploadAddons
          disabled={!!busy}
          onAdd={addAddonStream}
          onClose={() => setAddonsOpen(false)}
        />
      )}

      {linkOpen && (
        <form
          className="flex flex-wrap items-end gap-2 rounded-2xl border border-line bg-card p-3 shadow-card"
          onSubmit={(e) => {
            e.preventDefault();
            void submitLink();
          }}
        >
          {hasAllDebrid && (
            <label className="flex flex-col gap-1 text-[13px] text-muted">
              {t("upload.remote.linkSource")}
              <select value={directLink ? "direct" : "alldebrid"} disabled={!!busy} onChange={(e) => {
                setPreferDirect(e.target.value === "direct");
                setDirectDownload(null);
              }} className="h-10 rounded-xl border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none">
                <option value="alldebrid">AllDebrid</option>
                <option value="direct">{t("upload.remote.direct")}</option>
              </select>
            </label>
          )}
          <label className="flex min-w-60 flex-1 flex-col gap-1 text-[13px] text-muted">
            {t(directLink ? "upload.remote.directLabel" : "upload.remote.linkLabel")}
            <textarea
              value={link}
              onChange={(e) => {
                setLink(e.target.value);
                setDirectDownload(null);
              }}
              placeholder={t(directLink ? "upload.remote.directPlaceholder" : "upload.remote.linkPlaceholder")}
              aria-describedby="upload-link-help"
              autoFocus
              spellCheck={false}
              rows={3}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                  e.preventDefault();
                  e.currentTarget.form?.requestSubmit();
                }
              }}
              className="min-h-20 resize-y rounded-xl border border-line bg-field px-3 py-2 text-sm text-ink focus:border-violet-500 focus:outline-none"
            />
          </label>
          <Button type="submit" icon={<Link2 size={16} />} loading={busy === "link" || busy === "downloading"} disabled={!!busy || !!directDownload || !link.trim()}>
            {busy === "downloading" ? t("upload.remote.downloading") : busy === "link" ? t("upload.remote.reading") : t("upload.remote.linkAdd")}
          </Button>
          <Button type="button" variant="ghost" aria-label={t("common.cancel")} icon={<X size={16} />} disabled={!!busy} onClick={() => {
            setLinkOpen(false);
            setDirectDownload(null);
          }} />
          <p id="upload-link-help" className="w-full text-xs text-muted">{t(directLink ? "upload.remote.directHint" : "upload.remote.linkHint")}</p>
        </form>
      )}

      {locked && (
        <form
          className="flex flex-wrap items-end gap-2 rounded-2xl border border-line bg-card p-3 shadow-card"
          onSubmit={(e) => {
            e.preventDefault();
            void unlock();
          }}
        >
          <label className="flex min-w-60 flex-1 flex-col gap-1 text-[13px] text-muted">
            {t("upload.remote.passwordLabel", { n: locked.count })}
            <input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoFocus
              autoComplete="off"
              className="h-10 rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none"
            />
          </label>
          <Button type="submit" icon={<KeyRound size={16} />} loading={busy === locked.label} disabled={!!busy || !password}>
            {t("upload.remote.unlock")}
          </Button>
          <Button type="button" variant="ghost" aria-label={t("common.cancel")} icon={<X size={16} />} disabled={!!busy} onClick={() => setLocked(null)} />
        </form>
      )}

      {confirm && (
        <Notice tone="warn">
          <p>{t(ov.coordinator_joined ? "upload.confirmJoined" : "upload.confirm", { n: confirm.items.length })}</p>
          {!!coordinatorScope && (confirm.checks === null
            ? <p className="mt-2 text-xs" role="status">{t("upload.catalog.checking")}</p>
            : <ul className="mt-2 space-y-2">
                {confirm.items.filter((item) => !withoutMatchIds.has(item.id)).map((item) => (
                  <li key={item.id} className="rounded-lg border border-line bg-card p-2.5 text-xs">
                    <p className="break-words font-medium">{item.proposed ?? item.original}</p>
                    <CatalogDetails identity={item.catalog_identity} check={catalogResult(item.catalog_identity, confirm.checks, true)} expanded />
                  </li>
                ))}
                {withoutMatches.length > 0 && <li className="text-xs">{t("upload.catalog.noMatchesCount", { count: withoutMatches.length })}</li>}
              </ul>)}
          <div className="mt-3 flex flex-wrap gap-2">
            <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setConfirm(null)}>{t("common.cancel")}</Button>
            {confirm.checks && [...confirm.checks.values()].some((value) => value.status === "error") && (
              <Button variant="secondary" className="h-8 px-3 text-xs" disabled={!!busy} onClick={() => confirmUpload(confirm.items, confirm.account, true)}>{t("upload.catalog.retry")}</Button>
            )}
            {!!hasMatches && withoutMatches.length > 0 && (
              <Button variant="secondary" className="h-8 px-3 text-xs" disabled={!!busy || noAccount} onClick={() => doUpload(withoutMatches, confirm.account)}>{t("upload.catalog.onlyNew")}</Button>
            )}
            <Button className="h-8 px-3 text-xs" disabled={!!busy || !confirm.checks || noAccount} onClick={() => doUpload(confirm.items, confirm.account)}>
              {t(hasMatches ? "upload.catalog.includeMatches" : "upload.confirmYes")}
            </Button>
          </div>
        </Notice>
      )}

      {items.length === 0 ? (
        <div
          className={cx(
            "flex flex-col items-center gap-2 rounded-2xl border border-dashed px-6 py-12 text-center transition-colors",
            dragging ? "border-violet-500 bg-violet-50 dark:bg-violet-950/30" : "border-line",
          )}
        >
          <UploadCloud size={28} className="text-violet-500" />
          <p className="text-sm font-medium">{t("upload.empty")}</p>
          <p className="max-w-md text-xs text-muted">{t("upload.emptyHint")}</p>
        </div>
      ) : (
        <div className={cx("overflow-hidden rounded-2xl border bg-card shadow-card transition-colors", dragging ? "border-violet-500 ring-2 ring-violet-500/30" : "border-line")}>
          <div className="flex flex-wrap items-center gap-3 border-b border-line px-4 py-2.5 text-xs">
            <button type="button" className="font-medium text-violet-600 hover:underline dark:text-violet-400" disabled={!!busy} onClick={() => setSelected(new Set(readyIds))}>
              {t("renamer.selectReady")}
            </button>
            <button type="button" className="text-muted hover:text-ink disabled:opacity-50" disabled={!!busy || !missingLanguages.length} onClick={() => setSelected(new Set(missingLanguages.map((item) => item.id)))}>
              {t("upload.selectWithoutLanguage")}
            </button>
            <button type="button" className="text-muted hover:text-ink" disabled={!!busy} onClick={() => setSelected(new Set())}>
              {t("renamer.selectNone")}
            </button>
            <button type="button" className="font-medium text-violet-600 hover:underline disabled:opacity-50 dark:text-violet-400" disabled={!!busy || !selected.size} aria-expanded={editLanguages && !!selected.size} onClick={() => {
              setReplaceLanguages(false);
              setEditLanguages(!editLanguages);
            }}>
              {t("upload.editLanguages")}
            </button>
            <span className="ml-auto text-muted">{t("renamer.selected", { n: selected.size })}</span>
          </div>
          {editLanguages && selected.size > 0 && (
            <div className="border-b border-line px-4 py-2.5">
              <LanguageInput disabled={!!busy || !languageTargets.length} onSave={(languages) => run("languages", async () => {
                const state = await api.setLanguagesBulk([...selected], languages, replaceLanguages);
                setEditLanguages(false);
                return state;
              })} />
              <label className="mt-2 flex items-center gap-2 text-xs text-muted">
                <input type="checkbox" checked={replaceLanguages} disabled={!!busy} onChange={(e) => setReplaceLanguages(e.target.checked)} />
                {t("upload.replaceLanguages")}
              </label>
              <p className="mt-1 text-xs text-muted" aria-live="polite">{t("upload.languagesTargets", { count: languageTargets.length })}</p>
            </div>
          )}
          <ul className="divide-y divide-line">
            {items.map((it) => (
              <li key={it.id} className="flex items-start gap-3 px-4 py-3 hover:bg-field/60">
                <input
                  type="checkbox"
                  aria-label={it.original}
                  className="mt-1 h-4 w-4 accent-violet-600"
                  checked={selected.has(it.id)}
                  disabled={!!busy}
                  onChange={(e) =>
                    setSelected((s) => {
                      const n = new Set(s);
                      if (e.target.checked) n.add(it.id);
                      else n.delete(it.id);
                      return n;
                    })
                  }
                />
                <div className="min-w-0 flex-1">
                <button type="button" className="w-full text-left" onClick={() => setOpenId(it.id)}>
                  <div className="flex items-center gap-2">
                    {it.kind === "tv" ? <Tv size={14} className="shrink-0 text-muted" /> : <Clapperboard size={14} className="shrink-0 text-muted" />}
                    <span className="truncate text-[13px] text-muted" title={it.original}>
                      {it.original}
                    </span>
                    <StatusBadge status={it.status} />
                    {it.origin && <OriginBadge origin={it.origin} />}
                    {it.archive && <ArchiveBadge kind={it.archive} />}
                    {requestsFor(it).length > 0 && (
                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-50 px-2 py-0.5 text-[11px] font-medium text-amber-800 ring-1 ring-amber-200 dark:bg-amber-950/40 dark:text-amber-300 dark:ring-amber-900/60"
                        title={t("requests.tagTitle")}
                      >
                        <Hand size={11} />
                        {t("requests.tag")}
                      </span>
                    )}
                  </div>
                  <div className="mt-1 flex items-center gap-2">
                    <ArrowRight size={14} className="shrink-0 text-violet-500" />
                    <span className={cx("truncate text-sm font-medium", !it.proposed && "font-normal text-muted italic")} title={it.proposed ?? ""}>
                      {it.proposed ?? t("renamer.noProposal")}
                    </span>
                  </div>
                  <div className="mt-1 flex flex-wrap gap-x-3 text-[11px] text-muted">
                    {it.chosen && <span>{matchLine(it.chosen)}</span>}
                    {techLine(it) && <span>{techLine(it)}</span>}
                    {!!it.audio_languages.length && <span>{t("upload.effectiveLanguages", { languages: it.audio_languages.join(", ") })}</span>}
                    {it.moves.length > 1 && <span>+{it.moves.length - 1}</span>}
                  </div>
                  {problem(it.problem) && (
                    <div className="mt-1 flex items-center gap-1 text-[12px] text-amber-700 dark:text-amber-300">
                      <AlertTriangle size={12} />
                      {problem(it.problem)}
                    </div>
                  )}
                </button>
                {it.chosen && coordinatorScope && (
                  <CatalogDetails key={`${coordinatorScope}:${catalogKey(it.catalog_identity)}`} identity={it.catalog_identity} check={catalogResult(it.catalog_identity, catalog, true)} />
                )}
                {it.problem === "no_language" && (
                  <LanguageInput disabled={!!busy} onSave={(langs) => run("languages", () => api.setLanguages(it.id, langs))} />
                )}
                </div>
                {it.origin !== "browser" && (
                  <button
                    type="button"
                    title={t("upload.preview.button")}
                    aria-label={`${t("upload.preview.button")}: ${it.original}`}
                    disabled={previewing !== null}
                    onClick={() => void preview(it)}
                    className="mt-0.5 shrink-0 rounded-md p-1.5 text-muted hover:bg-field hover:text-violet-600 disabled:opacity-50 dark:hover:text-violet-300"
                  >
                    <Play size={15} className={cx(previewing === it.id && "animate-pulse text-violet-600 dark:text-violet-300")} />
                  </button>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}

      <Uploads
        list={list}
        onChange={refreshList}
        coordinatorScope={coordinatorScope}
        collaborating={ov.worker_running && !ov.usage.manual_pause}
        canPoweroff={ov.can_poweroff ?? !isWeb()}
        afterPlan={ov.upload_after ?? null}
        onSetAfter={async (plan) => {
          await ipc.setUploadAfter(plan);
          await refreshList();
          onChanged?.();
        }}
      />

      <TelegramSearch
        open={telegramOpen}
        onClose={() => setTelegramOpen(false)}
        onAdd={addTelegramFiles}
        onSettings={() => onSettings("telegram")}
      />

      <ItemSheet
        item={open}
        busy={busy}
        onClose={() => setOpenId(null)}
        run={run}
        api={api}
        action={{ label: t("upload.uploadThis"), icon: <UploadCloud size={16} />, disabled: noAccount || (open !== null && waitingForCatalog(open)) }}
        details={open?.chosen && coordinatorScope ? <CatalogDetails key={`${coordinatorScope}:${catalogKey(open.catalog_identity)}`} identity={open.catalog_identity} check={catalogResult(open.catalog_identity, catalog, true)} expanded /> : null}
        onRename={(id) => {
          const item = items.find((item) => item.id === id && item.status === "ready");
          if (!item) return;
          setOpenId(null);
          confirmUpload([item], chosen || null);
        }}
      />
    </div>
  );
}

function DownloadProgress({ progress, cancelling, archive7z, onCancel }: {
  progress?: DirectDownloadProgress;
  cancelling?: boolean;
  archive7z: boolean;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const fraction = progress?.total_bytes ? progress.downloaded_bytes / progress.total_bytes : undefined;
  const percent = fraction === undefined ? undefined : Math.floor(fraction * 100);
  const complete = percent === 100;
  const completedLabel = archive7z ? "upload.remote.extracting7z" : "upload.remote.downloadChecking";
  const title = t(cancelling ? "upload.remote.downloadCancelling" : complete ? completedLabel : "upload.remote.downloading");
  return (
    <section className="space-y-2 rounded-xl border border-line bg-card p-3" aria-label={t("upload.remote.downloadProgress")}>
      <div className="flex items-center justify-between gap-3">
        <p className="text-sm font-medium" role="status">{title}</p>
        <Button type="button" className="h-8 px-3 text-xs" variant="secondary" disabled={cancelling} onClick={onCancel}>
          {t("upload.remote.downloadCancel")}
        </Button>
      </div>
      <div role="progressbar" aria-label={t("upload.remote.downloadProgress")} aria-valuenow={percent}>
        {fraction === undefined
          ? <div className="h-2 animate-pulse rounded-full bg-violet-500/25 motion-reduce:animate-none" />
          : <ProgressBar value={fraction} />}
      </div>
      {progress && (
        <div className="flex flex-wrap justify-between gap-x-3 text-xs tabular-nums text-muted">
          <span>{formatBytes(progress.downloaded_bytes)} / {formatBytes(progress.total_bytes)} · {percent}%</span>
          {!complete && <span>{formatSpeed(progress.bytes_per_second)}</span>}
        </div>
      )}
    </section>
  );
}

/** Audio languages typed by hand when they could not be detected. */
function LanguageInput({ disabled, onSave }: { disabled: boolean; onSave: (languages: string[]) => void }) {
  const { t } = useTranslation();
  const [value, setValue] = useState("");
  const langs = value.split(/[,;\s]+/).filter(Boolean);
  return (
    <form
      className="mt-2 flex items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (langs.length) onSave(langs);
      }}
    >
      <input
        className="h-8 w-48 rounded-md border border-line bg-field px-2 text-[13px]"
        placeholder={t("upload.languagesPlaceholder")}
        aria-label={t("upload.languages")}
        disabled={disabled}
        value={value}
        onChange={(e) => setValue(e.target.value)}
      />
      <Button type="submit" variant="secondary" className="h-8 px-3 text-xs" disabled={disabled || !langs.length}>
        {t("upload.setLanguages")}
      </Button>
    </form>
  );
}

/** Upload speed of each running upload, from consecutive polls (smoothed). */
function useUploadSpeeds(list: LocalUpload[]): Record<string, number> {
  const last = useRef(new Map<string, { at: number; bytes: number; speed: number }>());
  const [speeds, setSpeeds] = useState<Record<string, number>>({});
  useEffect(() => {
    const now = Date.now();
    const next = new Map<string, { at: number; bytes: number; speed: number }>();
    const out: Record<string, number> = {};
    for (const u of list) {
      if (u.state !== "running" || u.paused) continue;
      const bytes = u.progress.bytes_uploaded;
      const prev = last.current.get(u.id);
      let cur = prev ?? { at: now, bytes, speed: 0 };
      const dt = prev ? (now - prev.at) / 1000 : 0;
      if (prev && dt >= 0.5) {
        const inst = Math.max(0, bytes - prev.bytes) / dt;
        cur = { at: now, bytes, speed: prev.speed ? prev.speed * 0.6 + inst * 0.4 : inst };
      }
      next.set(u.id, cur);
      out[u.id] = cur.speed;
    }
    last.current = next;
    setSpeeds(out);
  }, [list]);
  return speeds;
}

function Uploads({
  list,
  onChange,
  coordinatorScope,
  collaborating,
  canPoweroff,
  afterPlan,
  onSetAfter,
}: {
  list: LocalUpload[];
  onChange: () => Promise<void>;
  coordinatorScope: string;
  collaborating: boolean;
  canPoweroff: boolean;
  afterPlan: AfterPlan | null;
  onSetAfter: (plan: AfterPlan | null) => Promise<void>;
}) {
  const { t } = useTranslation();
  const speeds = useUploadSpeeds(list);
  const reviews = usePublicationReviews(list, coordinatorScope);
  // Upload waiting for confirmation to pause «Colaborar» before resuming.
  const [resumeId, setResumeId] = useState<string | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) setMenuOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setMenuOpen(false); };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [menuOpen]);
  async function resume(id: string, confirmed = false) {
    if (collaborating && !confirmed) {
      setResumeId(id);
      return;
    }
    setResumeId(null);
    if (collaborating) await ipc.setManualPause(true);
    await uploads.pause(id, false);
    onChange();
  }
  const problem = useProblem();
  // Finished upload waiting for confirmation to be uploaded again from scratch.
  const [pendingFresh, setPendingFresh] = useState<{ id: string; scope: string; check: CatalogCheck } | null>(null);
  const fresh = pendingFresh?.scope === coordinatorScope ? pendingFresh : null;
  const [freshError, setFreshError] = useState<{ id: string; text: string } | null>(null);
  function checkFresh(upload: LocalUpload) {
    const request = { id: upload.id, scope: coordinatorScope, check: catalogResult(upload.catalog_identity, null, !!coordinatorScope) };
    setPendingFresh(request);
    if (request.check.status === "checking") {
      void fetchCatalog([upload.catalog_identity]).then((checks) => {
        setPendingFresh((current) => current === request ? { ...request, check: catalogResult(upload.catalog_identity, checks, true) } : current);
      });
    }
  }
  async function uploadFresh(id: string) {
    setPendingFresh(null);
    try {
      await uploads.fresh(id);
      setFreshError(null);
    } catch (e) {
      setFreshError({ id, text: problem(errorText(e)) ?? errorText(e) });
    }
    onChange();
  }
  const [copyState, setCopyState] = useState<{ id: string; kind: "copied" | "unavailable" | "failed" } | null>(null);
  const [copyFallback, setCopyFallback] = useState<{ id: string; xml: string } | null>(null);
  const [publicationRetry, setPublicationRetry] = useState<{ id: string; sending: boolean; message?: string } | null>(null);

  async function retryPublication(id: string) {
    setPublicationRetry({ id, sending: true });
    let message: string | undefined;
    try {
      const status = await uploads.retryPublication(id);
      if (status === "failed") message = t("upload.retryPublication.failed");
    } catch (error) {
      const code = errorText(error);
      const key = code === "publication_unavailable" ? "unavailable"
        : code === "publication_target_changed" ? "targetChanged"
        : code === "publication_retry_in_progress" ? "inProgress" : "failed";
      message = t(`upload.retryPublication.${key}`);
    } finally {
      await onChange();
      setPublicationRetry(message ? { id, sending: false, message } : null);
    }
  }
  if (!list.length) return null;
  const activeCount = list.filter((u) => (u.state === "queued" || u.state === "running") && !u.paused).length;
  const isSelected = (action: AfterAction, scope: AfterScope) => afterPlan?.action === action && afterPlan?.scope === scope;
  async function togglePlan(action: AfterAction, scope: AfterScope) {
    setMenuOpen(false);
    await onSetAfter(isSelected(action, scope) ? null : { action, scope });
  }
  const planKey = afterPlan ? (`${afterPlan.action}_${afterPlan.scope}` as const) : null;
  const aside = activeCount > 0 ? (
    <div className="relative" ref={menuRef}>
      <Button
        variant="secondary"
        className="h-8 gap-1.5 px-2.5 text-xs"
        aria-haspopup="menu"
        aria-expanded={menuOpen}
        onClick={() => setMenuOpen((o) => !o)}
      >
        {afterPlan?.action === "poweroff" ? <Power size={13} className="text-red-500" /> : <Clock size={13} />}
        {planKey ? t(`upload.after.activeLabel.${planKey}`) : t("upload.after.trigger")}
        <ChevronDown size={13} />
      </Button>
      {menuOpen && (
        <div
          role="menu"
          className="absolute right-0 z-30 mt-1.5 w-64 rounded-xl border border-line bg-card p-1 shadow-xl"
        >
          {activeCount === 1 ? (
            <>
              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={isSelected("pause", "current")}
                onClick={() => void togglePlan("pause", "current")}
                className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-ink hover:bg-field"
              >
                <span className="flex items-center gap-2">
                  <Pause size={14} className="shrink-0 text-muted" />
                  {t("upload.after.pauseSingle")}
                </span>
                {isSelected("pause", "current") && <Check size={14} className="shrink-0 text-violet-600 dark:text-violet-400" />}
              </button>
              {canPoweroff && (
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={isSelected("poweroff", "current")}
                  onClick={() => void togglePlan("poweroff", "current")}
                  className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-950/40"
                >
                  <span className="flex items-center gap-2">
                    <Power size={14} className="shrink-0" />
                    {t("upload.after.poweroffSingle")}
                  </span>
                  {isSelected("poweroff", "current") && <Check size={14} className="shrink-0" />}
                </button>
              )}
            </>
          ) : (
            <>
              <p className="px-2.5 pb-1 pt-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
                {t("upload.after.pauseGroup")}
              </p>
              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={isSelected("pause", "current")}
                onClick={() => void togglePlan("pause", "current")}
                className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-ink hover:bg-field"
              >
                <span>{t("upload.after.current")}</span>
                {isSelected("pause", "current") && <Check size={14} className="shrink-0 text-violet-600 dark:text-violet-400" />}
              </button>
              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={isSelected("pause", "queue")}
                onClick={() => void togglePlan("pause", "queue")}
                className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-ink hover:bg-field"
              >
                <span>{t("upload.after.queue", { n: activeCount })}</span>
                {isSelected("pause", "queue") && <Check size={14} className="shrink-0 text-violet-600 dark:text-violet-400" />}
              </button>
              {canPoweroff && (
                <>
                  <div className="my-1 border-t border-line" />
                  <p className="px-2.5 pb-1 pt-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
                    {t("upload.after.poweroffGroup")}
                  </p>
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={isSelected("poweroff", "current")}
                    onClick={() => void togglePlan("poweroff", "current")}
                    className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-950/40"
                  >
                    <span>{t("upload.after.current")}</span>
                    {isSelected("poweroff", "current") && <Check size={14} className="shrink-0" />}
                  </button>
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={isSelected("poweroff", "queue")}
                    onClick={() => void togglePlan("poweroff", "queue")}
                    className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-950/40"
                  >
                    <span>{t("upload.after.queue", { n: activeCount })}</span>
                    {isSelected("poweroff", "queue") && <Check size={14} className="shrink-0" />}
                  </button>
                </>
              )}
            </>
          )}
        </div>
      )}
    </div>
  ) : undefined;
  return (
    <Section title={t("upload.list.title")} icon={<UploadCloud size={16} />} aside={aside}>
      {planKey && (
        <Notice
          tone={afterPlan?.action === "poweroff" ? "bad" : "warn"}
          action={
            <Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => void onSetAfter(null)}>
              {t("common.cancel")}
            </Button>
          }
        >
          <span className="flex items-center gap-2">
            {afterPlan?.action === "poweroff" ? <Power size={15} className="shrink-0" /> : <Clock size={15} className="shrink-0" />}
            {t(`upload.after.banner.${planKey}`, { n: activeCount })}
          </span>
        </Notice>
      )}
      <ul className="divide-y divide-line">
        {list.map((u) => {
          const live = u.state === "queued" || u.state === "running";
          const sendingPublication = publicationRetry?.id === u.id && publicationRetry.sending;
          const pct = u.total_bytes ? Math.min(100, Math.floor((u.progress.bytes_confirmed / u.total_bytes) * 100)) : 0;
          return (
            <li key={u.id} className="space-y-1.5 py-3 first:pt-0 last:pb-0">
              <div className="flex items-center gap-2">
                <span className="min-w-0 flex-1 truncate text-sm font-medium" title={u.title}>
                  {u.title}
                </span>
                {u.origin && <OriginBadge origin={u.origin} />}
                <span className={cx("inline-flex shrink-0 items-center rounded-full px-2 py-0.5 text-[11px] font-medium ring-1", live && u.paused ? uploadTone.cancelled : uploadTone[u.state])}>
                  {live && u.paused ? t("upload.state.paused") : t(`upload.state.${u.state}`)}
                </span>
                {live && (u.paused ? (
                  <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Play size={14} />} onClick={() => resume(u.id)}>
                    {t("dash.resume")}
                  </Button>
                ) : (
                  <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Pause size={14} />} onClick={() => uploads.pause(u.id, true).then(onChange)}>
                    {t("dash.pause")}
                  </Button>
                ))}
                {live ? (
                  <Button variant="ghost" className="h-7 px-2 text-xs" icon={<X size={14} />} onClick={() => uploads.cancel(u.id).then(onChange)}>
                    {t("common.cancel")}
                  </Button>
                ) : (
                  <Button variant="ghost" className="h-7 px-2 text-xs" title={t("upload.list.fresh")} aria-label={t("upload.list.fresh")} icon={<RotateCcw size={14} />} onClick={() => fresh?.id === u.id ? setPendingFresh(null) : checkFresh(u)} />
                )}
                {!live && (
                  <Button variant="ghost" className="h-7 px-2 text-xs" aria-label={t("upload.list.dismiss")} icon={<Trash2 size={14} />} disabled={sendingPublication} onClick={() => uploads.dismiss(u.id).then(onChange)} />
                )}
              </div>
              {resumeId === u.id && live && u.paused && (
                <Notice
                  tone="warn"
                  action={
                    <div className="flex shrink-0 gap-2">
                      <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setResumeId(null)}>
                        {t("common.cancel")}
                      </Button>
                      <Button className="h-8 px-3 text-xs" onClick={() => resume(u.id, true)}>
                        {t("upload.pauseCollaborateYes")}
                      </Button>
                    </div>
                  }
                >
                  {t("upload.collaborateActive")}
                </Notice>
              )}
              {fresh?.id === u.id && !live && (
                <Notice tone="warn">
                  <p>{t("upload.list.freshConfirm", { size: formatBytes(u.total_bytes) })}</p>
                  <CatalogDetails identity={u.catalog_identity} check={fresh.check} expanded />
                  <div className="mt-2 flex flex-wrap gap-2">
                    <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setPendingFresh(null)}>{t("common.cancel")}</Button>
                    {fresh.check.status === "error" && <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => checkFresh(u)}>{t("upload.catalog.retry")}</Button>}
                    <Button className="h-8 px-3 text-xs" icon={<RotateCcw size={14} />} disabled={fresh.check.status === "checking"} onClick={() => uploadFresh(u.id)}>{t("upload.list.freshYes")}</Button>
                  </div>
                </Notice>
              )}
              {freshError?.id === u.id && (
                <p className="flex items-center gap-1 text-[12px] text-red-700 dark:text-red-300">
                  <AlertTriangle size={12} className="shrink-0" />
                  {freshError.text}
                </p>
              )}
              {(u.state === "running" || u.state === "done") && (
                <div className="h-1.5 overflow-hidden rounded-full bg-field" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
                  <div className={cx("h-full rounded-full", u.state === "done" ? "bg-emerald-500" : "bg-violet-600")} style={{ width: `${u.state === "done" ? 100 : pct}%` }} />
                </div>
              )}
              <div className="flex flex-wrap gap-x-3 text-[11px] text-muted">
                <span>{t("upload.list.files", { n: u.files.length })}</span>
                <span>{u.account ?? t("upload.allAccountsShort")}</span>
                <span>
                  {u.state === "running" ? `${formatBytes(u.progress.bytes_confirmed)} / ` : ""}
                  {formatBytes(u.total_bytes)}
                </span>
                {u.state === "running" && !u.paused && speeds[u.id] !== undefined && (
                  <span className="tabular-nums">{formatSpeed(speeds[u.id]!)}</span>
                )}
                {u.files[0]?.folder.length ? <span className="truncate">{u.files[0].folder.join(" / ")}</span> : null}
              </div>
              {u.manifest_path && <p className="text-[11px] text-muted">{t("upload.list.manifestSaved")}: {u.manifest_path}</p>}
              {u.error && (
                <p className="flex items-center gap-1 text-[12px] text-red-700 dark:text-red-300">
                  <AlertTriangle size={12} className="shrink-0" />
                  <span className="break-all">{u.error}</span>
                </p>
              )}
              {u.coordinator && (
                <p className={cx("flex items-center gap-1 text-[12px]", u.coordinator === "submitted" ? "text-emerald-700 dark:text-emerald-300" : "text-amber-700 dark:text-amber-300")}>
                  {u.coordinator === "submitted" ? <CheckCircle2 size={12} /> : <AlertTriangle size={12} />}
                  {t(`upload.coordinator.${u.coordinator}`)}
                </p>
              )}
              {u.state === "done" && (u.coordinator === "submitted"
                ? <HistoryReviewLabel result={reviews?.get(u.id)} joined={!!coordinatorScope} />
                : !u.coordinator && <p className="text-xs text-muted">{t("upload.review.notSubmitted")}</p>)}
              {!!coordinatorScope && u.publication_retry_available && (
                <Button variant="secondary" className="mr-2 h-7 px-2 text-xs" icon={<RotateCcw size={13} />} disabled={!!publicationRetry?.sending} onClick={() => retryPublication(u.id)}>
                  {t(sendingPublication ? "upload.retryPublication.sending" : "upload.retryPublication.button")}
                </Button>
              )}
              {u.nzb_available && (
                <Button variant="secondary" className="h-7 px-2 text-xs" icon={<Copy size={13} />} onClick={async () => {
                  try {
                    const xml = await uploads.nzb(u.id);
                    if (!xml) {
                      setCopyState({ id: u.id, kind: "unavailable" });
                      return;
                    }
                    try {
                      if (!navigator.clipboard?.writeText) throw new Error("clipboard unavailable");
                      await navigator.clipboard.writeText(xml);
                      setCopyFallback(null);
                      setCopyState({ id: u.id, kind: "copied" });
                    } catch {
                      setCopyFallback({ id: u.id, xml });
                      setCopyState({ id: u.id, kind: "failed" });
                    }
                  } catch {
                    setCopyState({ id: u.id, kind: "unavailable" });
                  }
                }}>
                  {t(copyState?.id === u.id && copyState.kind === "copied" ? "upload.list.nzbCopied" : "upload.list.copyNzb")}
                </Button>
              )}
              {publicationRetry?.id === u.id && publicationRetry.message && (
                <p role="status" className="text-[12px] text-amber-700 dark:text-amber-300">{publicationRetry.message}</p>
              )}
              {copyState?.id === u.id && copyState.kind !== "copied" && (
                <p className="text-[12px] text-amber-700 dark:text-amber-300">{t(`upload.list.nzb${copyState.kind === "failed" ? "ClipboardFallback" : "Unavailable"}`)}</p>
              )}
              {copyFallback?.id === u.id && (
                <textarea
                  readOnly
                  aria-label={t("upload.list.nzbClipboardFallback")}
                  className="w-full rounded-lg border border-line bg-field p-2 font-mono text-xs text-ink"
                  rows={6}
                  autoFocus
                  value={copyFallback.xml}
                  onFocus={(event) => event.currentTarget.select()}
                />
              )}
              {u.state === "duplicate" && (
                <p className="flex items-center gap-1 text-[12px] text-amber-700 dark:text-amber-300">
                  <AlertTriangle size={12} />{t("upload.duplicate")}
                </p>
              )}
              {u.warnings.map((warning) => warning === "duplicate_check_unsupported" || warning === "duplicate_check_failed" || warning === "duplicate_after_upload" ? (
                <p key={warning} className="flex items-center gap-1 text-[12px] text-amber-700 dark:text-amber-300">
                  <AlertTriangle size={12} />{t(`upload.warning.${warning}`)}
                </p>
              ) : null)}
            </li>
          );
        })}
      </ul>
      <p className="mt-3 text-[11px] text-muted">{t("upload.list.privacy")}</p>
    </Section>
  );
}
