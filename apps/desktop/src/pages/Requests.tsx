// «Peticiones»: what people asked for on the request site, one row per film
// or series. Opening one shows TMDB's sheet and, for a series, its seasons
// with the requested episodes; an uploader ticks one, several or a whole
// season and takes them («En curso», so nobody else repeats them), lets them
// go (back to pending) or marks them done, and the rest stay as they were. Uploads from
// «Subir» are reported by the worker, and the site closes the requests they
// answer by itself. «Revisar id» holds what a catalog («Moria») lists as
// missing but Reborn already has under another TMDB id: nothing to upload,
// only the id to check.
import { ChevronDown, ChevronRight, Clapperboard, ExternalLink, Fingerprint, Hand, Link2, ListChecks, RefreshCw, Search, Star, Tv, Undo2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { PageNav, slice, usePages } from "../components/PageNav";
import { Button, Notice } from "../components/ui";
import { requests, type EpisodeName, type RequestItem, type TitleDetail, type TitleGroup, type TitleQuery, openExternal } from "../lib/ipc";
import { cx, errorText } from "./MediaRenamer";
import type { LinkTarget } from "./Links";
import { batchOf, type BatchTitle } from "./LinksBatch";
import Reports from "./Reports";

type Show = "open" | "in_progress" | "check_id" | "done";
type Kind = "" | "movie" | "series";
type Action = "in_progress" | "pending" | "done" | "check_id";

const statusTone: Record<RequestItem["status"], string> = {
  pending: "bg-field text-muted ring-line",
  approved: "bg-sky-50 text-sky-700 ring-sky-200 dark:bg-sky-950/40 dark:text-sky-300 dark:ring-sky-900/60",
  in_progress: "bg-violet-50 text-violet-700 ring-violet-200 dark:bg-violet-950/40 dark:text-violet-300 dark:ring-violet-900/60",
  check_id: "bg-sky-50 text-sky-700 ring-sky-200 dark:bg-sky-950/40 dark:text-sky-300 dark:ring-sky-900/60",
  rejected: "bg-red-50 text-red-700 ring-red-200 dark:bg-red-950/40 dark:text-red-300 dark:ring-red-900/60",
  done: "bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:ring-emerald-900/60",
};
const OPEN = new Set<RequestItem["status"]>(["pending", "in_progress"]);
/** Shown without «ver también las hechas», and changeable: open, or waiting for its id to be checked. */
const SHOWN = new Set<RequestItem["status"]>([...OPEN, "check_id"]);

/** Whether `r` may go to `to` from here. */
function canMove(r: RequestItem, to: Action): boolean {
  if (r.status === to) return false;
  switch (to) {
    case "in_progress": // nothing to upload while its id is being checked
      return r.status !== "check_id";
    case "pending": // let go of mine, or «falta de verdad»
      return r.mine || r.status === "check_id";
    default:
      return true;
  }
}

/** Text for an error code from the request site («requests_…[: detail]»). */
export function useRequestsError() {
  const { t } = useTranslation();
  return useCallback(
    (e: unknown) => {
      const code = errorText(e).split(":")[0]!.trim();
      const key = `requests.error.${code}`;
      const text = t(key);
      return text === key ? errorText(e) : text;
    },
    [t],
  );
}

/** «Temporada 2», «T2 E5», «Serie completa» or nothing for a film. */
export function requestScope(r: RequestItem, t: TFunction): string | null {
  if (r.type === "movie") return null;
  if (r.season === null) return t("requests.whole");
  if (r.episode === null) return t("requests.season", { s: r.season });
  return t("requests.episode", { s: r.season, e: r.episode });
}

/** «Película», «Serie completa · 12 capítulos en 3 temporadas»… */
function groupScope(g: TitleGroup, t: TFunction): string {
  if (g.type === "movie") return t("requests.film");
  const rs = g.requests;
  const parts: string[] = [];
  if (rs.some((r) => r.season === null)) parts.push(t("requests.whole"));
  const full = new Set(rs.filter((r) => r.season !== null && r.episode === null).map((r) => r.season));
  if (full.size === 1) parts.push(`${t("requests.season", { s: [...full][0] })} · ${t("requests.wholeSeason").toLowerCase()}`);
  else if (full.size > 1) parts.push(t("requests.fullSeasons", { count: full.size }));
  const eps = rs.filter((r) => r.episode !== null);
  if (eps.length === 1) parts.push(t("requests.episode", { s: eps[0]!.season, e: eps[0]!.episode }));
  else if (eps.length > 1) {
    const seasons = new Set(eps.map((r) => r.season));
    parts.push(`${t("requests.episodes", { count: eps.length })} ${seasons.size === 1 ? `(${t("requests.season", { s: [...seasons][0] })})` : t("requests.inSeasons", { count: seasons.size })}`);
  }
  return parts.join(" · ");
}

const seasonLabel = (s: number, t: TFunction) => (s === 0 ? t("requests.specials") : t("requests.season", { s }));

function StatusChip({ status, text }: { status: RequestItem["status"]; text?: string }) {
  const { t } = useTranslation();
  return (
    <span className={cx("inline-flex shrink-0 items-center rounded-full px-2 py-0.5 text-[11px] font-medium ring-1", statusTone[status])}>
      {text ?? t(`requests.status.${status}`)}
    </span>
  );
}

function Poster({ src, type, className }: { src: string | null | undefined; type: "movie" | "series"; className: string }) {
  // an image that cannot be loaded shows the icon, not a broken picture
  const [failed, setFailed] = useState<string | null>(null);
  return src?.startsWith("https://image.tmdb.org/") && src !== failed ? (
    <img src={src} alt="" onError={() => setFailed(src)} referrerPolicy="no-referrer" loading="lazy" className={cx("shrink-0 rounded-md bg-field object-cover", className)} />
  ) : (
    <div className={cx("flex shrink-0 items-center justify-center rounded-md bg-field text-muted", className)}>
      {type === "series" ? <Tv size={16} /> : <Clapperboard size={16} />}
    </div>
  );
}

/** In the desktop app a link with `target="_blank"` opens nothing: the
 * system browser is asked through the opener instead. */
function external(url: string) {
  return (e: React.MouseEvent) => {
    e.preventDefault();
    void openExternal(url);
  };
}

/** Titles ticked to look for their links together; kept while the app is open. */
let ticked = new Map<string, TitleGroup>();
/** Where the list was left, for coming back from another page. */
let saved: { show: Show; kind: Kind; q: string; mineOnly: boolean; page: number } = { show: "open", kind: "", q: "", mineOnly: false, page: 1 };
/** How many titles «Solo las mías» looks through at most. */
const MINE_AMONG = 1000;

export default function Requests({ onLinks, onLinksMany }: { onLinks: (target: LinkTarget) => void; onLinksMany: (titles: BatchTitle[]) => void }) {
  const { t } = useTranslation();
  const errorOf = useRequestsError();
  const [me, setMe] = useState<string | null>(null);
  /** «Peticiones» or «Reportes». */
  const [view, setView] = useState<"requests" | "reports">("requests");
  const [show, setShow] = useState<Show>(saved.show);
  const [kind, setKind] = useState<Kind>(saved.kind);
  const [text, setText] = useState(saved.q);
  const [q, setQ] = useState(saved.q);
  const [mineOnly, setMineOnly] = useState(saved.mineOnly);
  /** The title opened: "movie:78". */
  const [openKey, setOpenKey] = useState<string | null>(null);
  const [marked, setMarkedState] = useState(ticked);
  const mark = (groups: TitleGroup[], on: boolean) => {
    const next = new Map(ticked);
    for (const g of groups) on ? next.set(`${g.type}:${g.tmdb_id}`, g) : next.delete(`${g.type}:${g.tmdb_id}`);
    setMarkedState((ticked = next));
  };

  // the search waits until typing stops
  useEffect(() => {
    const h = setTimeout(() => setQ(text.trim()), 350);
    return () => clearTimeout(h);
  }, [text]);

  // «Solo las mías» looks at every page: those in progress are few
  const ask = useCallback(async (offset: number) => {
    const query = (status: Show, from: number): TitleQuery => ({ status, kind: kind || undefined, q: q || undefined, offset: from });
    if (!mineOnly) return requests.titles(query(show, offset));
    const all = await slice((from) => requests.titles(query(show === "open" ? "in_progress" : show, from)), 0, MINE_AMONG);
    const own = all.items.filter((g) => g.requests.some((r) => r.mine));
    return { total: own.length, items: own.slice(offset) };
  }, [show, kind, q, mineOnly]);
  const pages = usePages<TitleGroup>(ask, errorOf, saved.page);
  const { items: shown, loading, error, setError, load, page } = pages;
  useEffect(() => { saved = { show, kind, q, mineOnly, page }; }, [show, kind, q, mineOnly, page]);
  const listRef = useRef<HTMLDivElement>(null);
  const moved = () => { setOpenKey(null); listRef.current?.scrollIntoView({ block: "start" }); };

  useEffect(() => {
    requests.me().then((m) => setMe(m.label)).catch(() => setMe(null));
  }, []);

  // nothing to look for while the id is being checked, or once done
  const searchable = show === "open" || show === "in_progress";
  const allMarked = shown.length > 0 && shown.every((g) => marked.has(`${g.type}:${g.tmdb_id}`));

  return (
    <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 px-4 pt-5 pb-8 sm:px-6">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="text-2xl font-bold tracking-tight">{t("requests.title")}</h1>
          <p className="text-[13px] text-muted">{t("requests.subtitle")}</p>
        </div>
        {me && <span className="text-[13px] text-muted">{t("requests.you", { nick: me })}</span>}
      </header>

      <div className="flex self-start rounded-xl bg-field p-0.5" role="tablist" aria-label={t("requests.title")}>
        {(["requests", "reports"] as const).map((v) => (
          <button
            key={v}
            type="button"
            role="tab"
            aria-selected={view === v}
            onClick={() => setView(v)}
            className={cx("rounded-lg px-4 py-1.5 text-sm font-medium", view === v ? "bg-card text-ink shadow-sm" : "text-muted hover:text-ink")}
          >
            {t(`requests.view.${v}`)}
          </button>
        ))}
      </div>

      {view === "reports" ? (
        <Reports me={me} />
      ) : (
        <>
      {error && <Notice tone="bad">{error}</Notice>}

      <div className="flex flex-wrap items-center gap-2 rounded-2xl border border-line bg-card p-3 shadow-card">
        <div className="flex rounded-xl bg-field p-0.5" role="tablist">
          {(["open", "in_progress", "check_id", "done"] as Show[]).map((s) => (
            <button
              key={s}
              type="button"
              role="tab"
              aria-selected={show === s}
              onClick={() => setShow(s)}
              className={cx("rounded-lg px-3 py-1.5 text-[13px] font-medium", show === s ? "bg-card text-ink shadow-sm" : "text-muted hover:text-ink")}
            >
              {t(`requests.show.${s}`)}
            </button>
          ))}
        </div>
        <select
          value={kind}
          onChange={(e) => setKind(e.target.value as Kind)}
          aria-label={t("requests.all")}
          className="h-10 rounded-xl border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none"
        >
          <option value="">{t("requests.all")}</option>
          <option value="movie">{t("requests.movies")}</option>
          <option value="series">{t("requests.series")}</option>
        </select>
        <label className="relative min-w-48 flex-1">
          <Search size={15} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
          <input
            value={text}
            onChange={(e) => setText(e.target.value)}
            placeholder={t("requests.search")}
            aria-label={t("requests.search")}
            className="h-10 w-full rounded-xl border border-line bg-field pr-3 pl-9 text-sm text-ink focus:border-violet-500 focus:outline-none"
          />
        </label>
        <label className="flex items-center gap-2 text-[13px] text-muted">
          <input type="checkbox" className="h-4 w-4 accent-violet-600" checked={mineOnly} onChange={(e) => setMineOnly(e.target.checked)} />
          {t("requests.mineOnly")}
        </label>
        <Button variant="ghost" icon={<RefreshCw size={16} />} loading={loading} onClick={load} aria-label={t("requests.refresh")} title={t("requests.refresh")} />
      </div>

      {show === "check_id" && <Notice tone="info">{t("requests.checkIdHint")}</Notice>}

      {searchable && shown.length > 0 && (
        <div className={cx("flex flex-wrap items-center gap-3 text-[13px] text-muted", marked.size > 0 && "sticky top-0 z-10 rounded-2xl border border-line bg-card px-4 py-2.5 shadow-card")}>
          <label className="flex items-center gap-2">
            <input type="checkbox" className="h-4 w-4 accent-violet-600" checked={allMarked} onChange={(e) => mark(shown, e.target.checked)} />
            {t("requests.links.all")}
          </label>
          <span className="flex-1" />
          {marked.size > 0 && (
            <>
              <Button variant="ghost" className="h-8 px-3 text-xs" onClick={() => setMarkedState((ticked = new Map()))}>{t("requests.links.none")}</Button>
              <Button className="h-8 px-3 text-xs" icon={<Link2 size={14} />} onClick={() => onLinksMany([...marked.values()].map(batchOf))}>{t("requests.links.search", { count: marked.size })}</Button>
            </>
          )}
        </div>
      )}

      <div ref={listRef} className="scroll-mt-16"><PageNav pages={pages} label={t("requests.titles", { count: pages.total })} onMove={moved} /></div>
      <div className="rounded-2xl border border-line bg-card shadow-card">
        {shown.length === 0 ? (
          <p className="px-4 py-8 text-center text-sm text-muted">{loading ? "…" : t("requests.empty")}</p>
        ) : (
          <ul className="divide-y divide-line">
            {shown.map((g) => {
              const key = `${g.type}:${g.tmdb_id}`;
              return (
                <TitleRow
                  key={key}
                  group={g}
                  open={openKey === key}
                  onToggle={() => setOpenKey((k) => (k === key ? null : key))}
                  onChanged={load}
                  onError={(e) => setError(e)}
                  onLinks={onLinks}
                  onLinksMany={onLinksMany}
                  marked={searchable ? marked.has(key) : null}
                  onMark={(on) => mark([g], on)}
                />
              );
            })}
          </ul>
        )}
      </div>
      <PageNav pages={pages} label={t("requests.titles", { count: pages.total })} onMove={moved} />
        </>
      )}
    </div>
  );
}

function TitleRow({ group: g, open, onToggle, onChanged, onError, onLinks, onLinksMany, marked, onMark }: { onLinksMany: (titles: BatchTitle[]) => void; marked: boolean | null; onMark: (on: boolean) => void; group: TitleGroup; open: boolean; onToggle: () => void; onChanged: () => void; onError: (e: string) => void; onLinks: (target: LinkTarget) => void }) {
  const { t } = useTranslation();
  const statuses = new Set(g.requests.map((r) => r.status));
  const inProgress = g.requests.filter((r) => r.status === "in_progress").length;
  const sources = [...new Set(g.requests.map((r) => r.source).filter((s): s is string => !!s))];
  const mine = g.requests.some((r) => r.mine);
  const others = [...new Set(g.requests.filter((r) => r.status === "in_progress" && !r.mine && r.handled_by).map((r) => r.handled_by!))];
  return (
    <li>
      <div className="flex items-center hover:bg-field/60">
      {marked !== null && (
        <label className="flex cursor-pointer self-stretch pl-4">
          <input type="checkbox" className="h-4 w-4 self-center accent-violet-600" aria-label={t("requests.links.mark", { name: g.title ?? `TMDB ${g.tmdb_id}` })} checked={marked} onChange={(e) => onMark(e.target.checked)} />
        </label>
      )}
      <button type="button" onClick={onToggle} aria-expanded={open} className="flex min-w-0 flex-1 items-center gap-3 px-4 py-3 text-left">
        <Poster src={g.poster} type={g.type} className="h-14 w-10" />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="truncate text-sm font-medium" title={g.title ?? undefined}>
              {g.title ?? `TMDB ${g.tmdb_id}`}
              {g.year ? <span className="font-normal text-muted"> ({g.year})</span> : null}
            </span>
            {statuses.size === 1 ? (
              <StatusChip status={[...statuses][0]!} />
            ) : inProgress ? (
              <StatusChip status="in_progress" text={t("requests.inProgressN", { n: inProgress })} />
            ) : (
              <StatusChip status={g.requests[0]!.status} />
            )}
          </div>
          <div className="mt-1 flex flex-wrap gap-x-3 text-[11px] text-muted">
            <span className="font-medium text-ink/80">{groupScope(g, t)}</span>
            <span>{t("requests.votes", { n: g.votes })}</span>
            {mine && <span>{t("requests.byYou")}</span>}
            {others.length > 0 && <span>{t("requests.by", { who: others.join(", ") })}</span>}
            {sources.map((s) => (
              <span key={s}>{t("requests.imported", { source: s })}</span>
            ))}
          </div>
        </div>
        {open ? <ChevronDown size={16} className="shrink-0 text-muted" /> : <ChevronRight size={16} className="shrink-0 text-muted" />}
      </button>
      </div>
      {open && <TitlePanel group={g} onChanged={onChanged} onError={onError} onLinks={onLinks} onLinksMany={onLinksMany} />}
    </li>
  );
}

/** Requests this worker may change: open, and not «En curso» with someone else. */
const changeable = (r: RequestItem) => SHOWN.has(r.status) && !(r.status === "in_progress" && !r.mine);

function TitlePanel({ group, onChanged, onError, onLinks, onLinksMany }: { onLinksMany: (titles: BatchTitle[]) => void; group: TitleGroup; onChanged: () => void; onError: (e: string) => void; onLinks: (target: LinkTarget) => void }) {
  const { t } = useTranslation();
  const errorOf = useRequestsError();
  const [detail, setDetail] = useState<TitleDetail | null>(null);
  const [failed, setFailed] = useState(false);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  // ticked episodes with no request of their own yet ("season:episode"), covered by a whole request
  const [selectedEps, setSelectedEps] = useState<Set<string>>(new Set());
  const [showClosed, setShowClosed] = useState(false);
  const [busy, setBusy] = useState<Action | null>(null);
  const [message, setMessage] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      const d = await requests.title(group.type, group.tmdb_id);
      setDetail(d);
      setSelected((s) => new Set([...s].filter((id) => d.requests.some((r) => r.id === id && changeable(r)))));
      setFailed(false);
    } catch (e) {
      setFailed(true);
      onError(errorOf(e));
    }
  }, [group.type, group.tmdb_id, onError, errorOf]);

  useEffect(() => {
    reload();
  }, [reload]);

  const rows = useMemo(() => (detail?.requests ?? group.requests).filter((r) => showClosed || SHOWN.has(r.status)), [detail, group.requests, showClosed]);
  const closedCount = (detail?.requests ?? []).filter((r) => !SHOWN.has(r.status)).length;
  const editable = rows.filter(changeable);
  const commonNote = useMemo(() => {
    const n = new Map<string, number>();
    for (const r of rows) if (r.note) n.set(r.note, (n.get(r.note) ?? 0) + 1);
    return rows.length > 1 ? [...n].sort((a, b) => b[1] - a[1])[0]?.[0] : undefined;
  }, [rows]);
  // a whole series asked for: every season shows, so a few episodes can be picked
  const wholeSeries = group.type === "series" && (detail?.requests ?? group.requests).some((r) => r.season === null && OPEN.has(r.status));
  const fromSheet = wholeSeries ? (detail?.info?.seasons ?? []).filter((s) => s.season > 0 && s.episodes > 0).map((s) => s.season) : [];
  const seasons = [...new Set([...rows.filter((r) => r.season !== null).map((r) => r.season!), ...fromSheet])].sort((a, b) => (a === 0 ? 1 : b === 0 ? -1 : a - b));
  const picked = rows.filter((r) => selected.has(r.id));
  const pickedCount = picked.length + selectedEps.size;

  const toggle = (ids: number[], on: boolean) =>
    setSelected((s) => {
      const n = new Set(s);
      for (const id of ids) on ? n.add(id) : n.delete(id);
      return n;
    });
  const toggleEps = (keys: string[], on: boolean) =>
    setSelectedEps((s) => {
      const n = new Set(s);
      for (const k of keys) on ? n.add(k) : n.delete(k);
      return n;
    });

  async function act(status: Action) {
    const ids = picked.filter((r) => canMove(r, status)).map((r) => r.id);
    // episodes with no request of their own are pending: taking or finishing them makes their request
    const episodes =
      status === "pending" || status === "check_id"
        ? []
        : [...selectedEps].map((k) => {
            const [season, episode] = k.split(":").map(Number);
            return { season: season!, episode: episode! };
          });
    if (ids.length === 0 && episodes.length === 0) return;
    setBusy(status);
    try {
      const r = await requests.setStatusMany(ids, status, episodes.length ? { tmdbId: group.tmdb_id, episodes } : undefined);
      setSelected(new Set());
      setSelectedEps(new Set());
      setMessage(r.skipped.length ? t("requests.bulkSkipped", { changed: r.changed.length, skipped: r.skipped.length }) : null);
      await reload();
      onChanged();
    } catch (e) {
      onError(errorOf(e));
      await reload();
    } finally {
      setBusy(null);
    }
  }

  /** Everything ticked, together; with nothing ticked, the title with all that is asked of it. */
  function findLinks() {
    if (group.type === "movie" || pickedCount === 0) return onLinks({ kind: group.type, tmdbId: group.tmdb_id, asked: true });
    const episodes = [...selectedEps].map((k) => k.split(":").map(Number) as [number, number]);
    onLinksMany([{ ...batchOf({ ...group, requests: detail?.requests ?? group.requests }), only: { ids: picked.map((r) => r.id), episodes } }]);
  }

  const info = detail?.info;
  return (
    <div className="flex flex-col gap-4 border-t border-line bg-field/30 px-4 py-4">
      <Sheet group={group} detail={detail} failed={failed} />

      <div className="flex flex-wrap items-center gap-3 text-[12px]">
        {commonNote && <span className="text-muted">{commonNote}</span>}
        <span className="flex-1" />
        <Button variant="secondary" className="h-8 px-3 text-xs" icon={<Link2 size={14} />} onClick={findLinks}>{t("links.tab")}{group.type === "series" && pickedCount > 0 && ` (${pickedCount})`}</Button>
        {closedCount > 0 && (
          <label className="flex items-center gap-2 text-muted">
            <input type="checkbox" className="h-4 w-4 accent-violet-600" checked={showClosed} onChange={(e) => setShowClosed(e.target.checked)} />
            {t("requests.showClosed")} ({closedCount})
          </label>
        )}
        {editable.length > 1 && (
          <Button variant="ghost" className="h-7 px-2 text-xs" onClick={() => toggle(editable.map((r) => r.id), !editable.every((r) => selected.has(r.id)))}>
            {editable.every((r) => selected.has(r.id)) ? t("requests.clearSelection") : t("requests.selectAll")}
          </Button>
        )}
      </div>

      {rows.length === 0 ? (
        <p className="text-sm text-muted">{t("requests.nothingOpen")}</p>
      ) : (
        <div className="flex flex-col gap-2">
          {rows.some((r) => r.season === null) && (
            <ul className="divide-y divide-line rounded-xl border border-line bg-card">
              {rows
                .filter((r) => r.season === null)
                .map((r) => (
                  <RequestLine key={r.id} r={r} label={group.type === "movie" ? t("requests.film") : t("requests.whole")} sub={group.type === "movie" ? null : t("requests.wholeHint")} commonNote={commonNote} selected={selected.has(r.id)} onSelect={(on) => toggle([r.id], on)} />
                ))}
            </ul>
          )}
          {seasons.map((s) => (
            <SeasonBlock
              key={s}
              tmdbId={group.tmdb_id}
              season={s}
              total={info?.seasons.find((x) => x.season === s)?.episodes ?? null}
              name={info?.seasons.find((x) => x.season === s)?.name ?? null}
              rows={rows.filter((r) => r.season === s)}
              startOpen={seasons.length === 1}
              hasSheet={!!info}
              commonNote={commonNote}
              selected={selected}
              toggle={toggle}
              wholeSeries={wholeSeries}
              selectedEps={selectedEps}
              toggleEps={toggleEps}
            />
          ))}
        </div>
      )}

      {message && <Notice tone="warn">{message}</Notice>}

      {pickedCount > 0 && (
        <div className="sticky bottom-0 flex flex-wrap items-center gap-2 rounded-xl border border-line bg-card px-3 py-2 shadow-card">
          <span className="flex-1 text-[13px] font-medium">{t("requests.selected", { count: pickedCount })}</span>
          {(selectedEps.size > 0 || picked.some((r) => canMove(r, "in_progress"))) && (
            <Button variant="secondary" className="h-8 px-3 text-xs" icon={<Hand size={14} />} loading={busy === "in_progress"} disabled={busy !== null} onClick={() => act("in_progress")}>
              {t("requests.take")}
            </Button>
          )}
          {picked.some((r) => r.mine) && (
            <Button variant="ghost" className="h-8 px-3 text-xs" icon={<Undo2 size={14} />} loading={busy === "pending"} disabled={busy !== null} onClick={() => act("pending")}>
              {t("requests.release")}
            </Button>
          )}
          {!picked.some((r) => r.mine) && picked.some((r) => r.status === "check_id") && (
            <Button variant="ghost" className="h-8 px-3 text-xs" icon={<Undo2 size={14} />} loading={busy === "pending"} disabled={busy !== null} onClick={() => act("pending")} title={t("requests.reallyMissingHint")}>
              {t("requests.reallyMissing")}
            </Button>
          )}
          {picked.some((r) => canMove(r, "check_id")) && (
            <Button variant="ghost" className="h-8 px-3 text-xs" icon={<Fingerprint size={14} />} loading={busy === "check_id"} disabled={busy !== null} onClick={() => act("check_id")} title={t("requests.toCheckIdHint")}>
              {t("requests.toCheckId")}
            </Button>
          )}
          <Button variant="secondary" className="h-8 px-3 text-xs" icon={<ListChecks size={14} />} loading={busy === "done"} disabled={busy !== null} onClick={() => act("done")}>
            {t("requests.markDone")}
          </Button>
          <Button variant="ghost" className="h-8 px-3 text-xs" disabled={busy !== null} onClick={() => (setSelected(new Set()), setSelectedEps(new Set()))}>
            {t("requests.clearSelection")}
          </Button>
        </div>
      )}
    </div>
  );
}

function Sheet({ group: g, detail, failed }: { group: TitleGroup; detail: TitleDetail | null; failed: boolean }) {
  const { t } = useTranslation();
  const i = detail?.info;
  const statusKey = i?.status ? `requests.tmdbStatus.${i.status}` : null;
  const facts = [
    g.year ?? i?.year,
    i?.runtime ? (g.type === "movie" ? t("requests.runtime", { n: i.runtime }) : t("requests.runtimeEp", { n: i.runtime })) : null,
    g.type === "series" && i?.seasons.length ? t("requests.seasons", { count: i.seasons.filter((s) => s.season > 0).length }) : null,
    statusKey ? (t(statusKey) === statusKey ? i!.status : t(statusKey)) : null,
  ].filter(Boolean);
  const tmdbUrl = `https://www.themoviedb.org/${g.type === "series" ? "tv" : "movie"}/${g.tmdb_id}`;
  return (
    <div className="flex gap-4">
      <Poster src={i?.poster ?? g.poster} type={g.type} className="h-36 w-24" />
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <div className="text-[15px] font-semibold">{i?.title ?? g.title ?? `TMDB ${g.tmdb_id}`}</div>
        {i?.original_title && i.original_title !== (i.title ?? g.title) && <div className="text-[12px] text-muted">{i.original_title}</div>}
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-muted">
          {i?.rating ? (
            <span className="inline-flex items-center gap-1 font-medium text-amber-600 dark:text-amber-400">
              <Star size={12} className="fill-current" />
              {i.rating.toLocaleString()}
            </span>
          ) : null}
          {facts.map((f) => (
            <span key={String(f)}>{f}</span>
          ))}
        </div>
        {i?.genres.length ? (
          <div className="flex flex-wrap gap-1">
            {i.genres.map((x) => (
              <span key={x} className="rounded-full bg-field px-2 py-0.5 text-[11px] text-muted ring-1 ring-line">
                {x}
              </span>
            ))}
          </div>
        ) : null}
        {i?.tagline && <p className="text-[12px] text-muted italic">{i.tagline}</p>}
        <p className="text-[13px] leading-relaxed text-ink/90">{i?.overview ?? (detail ? (i ? t("requests.noOverview") : t("requests.noSheet")) : failed ? t("requests.noSheet") : "…")}</p>
        <div className="flex flex-wrap gap-3 text-[12px]">
          <a href={tmdbUrl} target="_blank" rel="noreferrer" onClick={external(tmdbUrl)} className="inline-flex items-center gap-1 text-violet-600 hover:underline dark:text-violet-400">
            TMDB {g.tmdb_id} <ExternalLink size={11} />
          </a>
          {i?.imdb_id && (
            <a href={`https://www.imdb.com/title/${i.imdb_id}/`} target="_blank" rel="noreferrer" onClick={external(`https://www.imdb.com/title/${i.imdb_id}/`)} className="inline-flex items-center gap-1 text-violet-600 hover:underline dark:text-violet-400">
              IMDb <ExternalLink size={11} />
            </a>
          )}
        </div>
      </div>
    </div>
  );
}

function SeasonBlock({
  tmdbId,
  season,
  total,
  name,
  rows,
  startOpen,
  hasSheet,
  commonNote,
  selected,
  toggle,
  wholeSeries,
  selectedEps,
  toggleEps,
}: {
  tmdbId: number;
  season: number;
  total: number | null;
  name: string | null;
  rows: RequestItem[];
  startOpen: boolean;
  hasSheet: boolean;
  commonNote: string | undefined;
  selected: Set<number>;
  toggle: (ids: number[], on: boolean) => void;
  wholeSeries: boolean;
  selectedEps: Set<string>;
  toggleEps: (keys: string[], on: boolean) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(startOpen);
  const [names, setNames] = useState<Map<number, EpisodeName> | null>(null);
  const [have, setHave] = useState<Set<number> | null>(null);
  // the season was ticked before its episodes were known: tick them once they are
  const [tickWhenLoaded, setTickWhenLoaded] = useState(false);
  const editable = rows.filter(changeable);
  const eps = rows.filter((r) => r.episode !== null);
  // asked for whole (the season or the series): every episode can be picked
  const coverWhole = rows.some((r) => r.episode === null && OPEN.has(r.status)) ? t("requests.askedWholeSeason") : wholeSeries ? t("requests.askedWhole") : null;
  const byEp = new Set(eps.map((r) => r.episode!));
  const virtual = coverWhole && names ? [...names.keys()].filter((e) => !byEp.has(e)).sort((a, b) => a - b) : [];
  const free = virtual.filter((e) => !have?.has(e)).map((e) => `${season}:${e}`);
  const n = editable.filter((r) => selected.has(r.id)).length + free.filter((k) => selectedEps.has(k)).length;
  const all = editable.length + free.length;
  const counts = new Map<RequestItem["status"], number>();
  for (const r of rows) counts.set(r.status, (counts.get(r.status) ?? 0) + 1);

  useEffect(() => {
    if (!open || !hasSheet || names) return;
    let gone = false;
    requests
      .episodes(tmdbId, season)
      .then((list) => {
        if (gone) return;
        setNames(new Map(list.episodes.map((e) => [e.episode, e])));
        setHave(list.have ? new Set(list.have) : null);
        if (tickWhenLoaded && coverWhole) {
          const got = new Set(list.have ?? []);
          toggleEps(list.episodes.filter((e) => !byEp.has(e.episode) && !got.has(e.episode)).map((e) => `${season}:${e.episode}`), true);
          setTickWhenLoaded(false);
        }
      })
      .catch(() => {});
    return () => {
      gone = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, hasSheet, names, tmdbId, season]);

  const label = seasonLabel(season, t);
  return (
    <div className="rounded-xl border border-line bg-card">
      <div className="flex flex-wrap items-center gap-2 px-3 py-2">
        {(editable.length > 0 || coverWhole) && (
          <input
            type="checkbox"
            className="h-4 w-4 accent-violet-600"
            aria-label={label}
            checked={n > 0 && n === all}
            ref={(el) => {
              if (el) el.indeterminate = n > 0 && n < all;
            }}
            onChange={(e) => {
              toggle(editable.map((r) => r.id), e.target.checked);
              toggleEps(free, e.target.checked);
              if (coverWhole && !names && hasSheet) {
                setTickWhenLoaded(e.target.checked);
                setOpen(true);
              }
            }}
          />
        )}
        <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex min-w-0 flex-1 flex-wrap items-center gap-2 text-left">
          {open ? <ChevronDown size={14} className="text-muted" /> : <ChevronRight size={14} className="text-muted" />}
          <span className="text-[13px] font-semibold">
            {label}
            {name && name !== label ? <span className="font-normal text-muted"> · {name}</span> : null}
          </span>
          <span className="text-[12px] text-muted">
            {coverWhole
              ? [coverWhole, total ? t("requests.episodesTotal", { n: total }) : null, have?.size ? t("requests.inRebornCount", { n: have.size }) : null].filter(Boolean).join(" · ")
              : [rows.some((r) => r.episode === null) ? t("requests.wholeSeason").toLowerCase() : null, eps.length ? (total ? t("requests.seasonCount", { n: eps.length, total }) : t("requests.episodes", { count: eps.length })) : null]
                  .filter(Boolean)
                  .join(" + ")}
          </span>
          <span className="flex-1" />
          {[...counts].map(([s, c]) => (
            <StatusChip key={s} status={s} text={`${c} · ${t(`requests.status.${s}`)}`} />
          ))}
        </button>
      </div>
      {open && (
        <ul className="divide-y divide-line border-t border-line">
          {rows
            .filter((r) => r.episode === null)
            .map((r) => (
              <RequestLine key={r.id} r={r} label={t("requests.wholeSeason")} commonNote={commonNote} selected={selected.has(r.id)} onSelect={(on) => toggle([r.id], on)} />
            ))}
          {coverWhole && !names && <li className="px-3 py-2 text-[12px] text-muted">{hasSheet ? t("requests.loadingEpisodes") : t("requests.noEpisodeList")}</li>}
          {[...eps.map((r) => [r.episode!, r] as const), ...virtual.map((e) => [e, null] as const)]
            .sort((a, b) => a[0] - b[0])
            .map(([e, r]) => {
              const label = t("requests.episode", { s: season, e });
              const sub = names?.get(e)?.name ?? null;
              if (r) return <RequestLine key={r.id} r={r} label={label} sub={sub} commonNote={commonNote} selected={selected.has(r.id)} onSelect={(on) => toggle([r.id], on)} />;
              const inReborn = !!have?.has(e);
              const key = `${season}:${e}`;
              return <WholeEpisodeLine key={key} label={label} sub={sub} inReborn={inReborn} selected={selectedEps.has(key)} onSelect={(on) => toggleEps([key], on)} />;
            })}
        </ul>
      )}
    </div>
  );
}

/** An episode of a series (or season) asked for whole, with no request of its own yet. */
function WholeEpisodeLine({ label, sub, inReborn, selected, onSelect }: { label: string; sub: string | null; inReborn: boolean; selected: boolean; onSelect: (on: boolean) => void }) {
  const { t } = useTranslation();
  return (
    <li className={cx("flex items-center gap-3 px-3 py-2", inReborn && "opacity-60")}>
      <input type="checkbox" className="h-4 w-4 accent-violet-600 disabled:opacity-30" aria-label={label} disabled={inReborn} checked={selected && !inReborn} onChange={(e) => onSelect(e.target.checked)} />
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px]">
          <span className="font-medium">{label}</span>
          {sub ? <span className="text-muted"> · {sub}</span> : null}
        </div>
        {inReborn && <div className="truncate text-[11px] text-muted">{t("requests.alreadyInReborn")}</div>}
      </div>
      <StatusChip status={inReborn ? "done" : "pending"} text={inReborn ? t("requests.inReborn") : undefined} />
    </li>
  );
}

function RequestLine({ r, label, sub, commonNote, selected, onSelect }: { r: RequestItem; label: string; sub?: string | null; commonNote: string | undefined; selected: boolean; onSelect: (on: boolean) => void }) {
  const { t } = useTranslation();
  const can = changeable(r);
  const extra = [
    r.handled_by && r.status !== "pending" && r.status !== "check_id" ? (r.mine ? t("requests.byYou") : t("requests.by", { who: r.handled_by })) : null,
    r.note && r.note !== commonNote ? r.note : null,
  ].filter(Boolean);
  return (
    <li className={cx("flex items-center gap-3 px-3 py-2", !SHOWN.has(r.status) && "opacity-60")}>
      <input type="checkbox" className="h-4 w-4 accent-violet-600 disabled:opacity-30" aria-label={label} disabled={!can} checked={selected} onChange={(e) => onSelect(e.target.checked)} />
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px]">
          <span className="font-medium">{label}</span>
          {sub ? <span className="text-muted"> · {sub}</span> : null}
        </div>
        {extra.length > 0 && <div className="truncate text-[11px] text-muted">{extra.join(" · ")}</div>}
      </div>
      {r.votes > 0 && <span className="text-[11px] text-muted">{t("requests.votes", { n: r.votes })}</span>}
      <StatusChip status={r.status} />
    </li>
  );
}
