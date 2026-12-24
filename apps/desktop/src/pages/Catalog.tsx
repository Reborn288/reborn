import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronLeft, ChevronRight, Download, Film, Link2, Loader2, Play, RotateCcw, Search, SlidersHorizontal, Tv } from "lucide-react";
import { Button, Input, Notice } from "../components/ui";
import {
  catalog,
  type CatalogBrowseRequest,
  type CatalogBrowseResponse,
  type CatalogBrowseVersion,
  type CatalogFacets,
  type CatalogFacetValue,
  type CatalogTitle,
  type Overview,
} from "../lib/ipc";
import type { LinkTarget } from "./Links";
import type { BatchTitle } from "../lib/linkGoals";
import { batchOfCatalog } from "./LinksBatch";
import { errorText, useProblem } from "./MediaRenamer";
import { VersionDetails } from "./UploadCatalog";

const PAGE_SIZE = 50;
const GB = 1024 ** 3;

type Filters = Required<Pick<CatalogBrowseRequest,
  "resolutions" | "sources" | "hdr" | "video_codecs" | "audio_languages" | "subtitle_languages" | "genres" | "mine" | "sort">> & {
  kind: "movie" | "tv" | null;
  search: string;
  year_min: string;
  year_max: string;
  size_min: string;
  size_max: string;
  review: CatalogBrowseRequest["review"];
  versions: CatalogBrowseRequest["versions"];
};

const EMPTY: Filters = {
  kind: null, search: "", resolutions: [], sources: [], hdr: [], video_codecs: [], audio_languages: [], subtitle_languages: [], genres: [],
  year_min: "", year_max: "", size_min: "", size_max: "", review: null, versions: null, mine: false, sort: "newest",
};

// Kept between tab changes (the page unmounts when another tab is shown).
let saved: { filters: Filters; page: number } = { filters: EMPTY, page: 0 };
/** Titles ticked to look for their links together, from any page of results. */
let ticked = new Map<string, BatchTitle>();

function num(text: string, scale = 1): number | null {
  const n = Number(text.replace(",", "."));
  return text.trim() && Number.isFinite(n) && n >= 0 ? Math.round(n * scale) : null;
}

function request(f: Filters, page: number): CatalogBrowseRequest {
  return {
    kind: f.kind, search: f.search.trim() || null,
    resolutions: f.resolutions, sources: f.sources, hdr: f.hdr, video_codecs: f.video_codecs,
    audio_languages: f.audio_languages, subtitle_languages: f.subtitle_languages, genres: f.genres,
    year_min: num(f.year_min), year_max: num(f.year_max), size_min: num(f.size_min, GB), size_max: num(f.size_max, GB),
    review: f.review, versions: f.versions, mine: f.mine, sort: f.sort, page, page_size: PAGE_SIZE,
  };
}

function activeCount(f: Filters): number {
  return [f.kind, f.review, f.versions, f.mine || null, f.year_min || f.year_max || null, f.size_min || f.size_max || null].filter(Boolean).length
    + f.resolutions.length + f.sources.length + f.hdr.length + f.video_codecs.length + f.audio_languages.length + f.subtitle_languages.length + f.genres.length;
}

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const id = setTimeout(() => setV(value), ms);
    return () => clearTimeout(id);
  }, [value, ms]);
  return v;
}

function poster(path: string | null): string | null {
  if (!path) return null;
  if (path.startsWith("https://image.tmdb.org/")) return path;
  return /^\/[\w.-]+$/.test(path) ? `https://image.tmdb.org/t/p/w154${path}` : null;
}

type Status = { kind: "loading" } | { kind: "ready"; data: CatalogBrowseResponse; req: CatalogBrowseRequest } | { kind: "unsupported" } | { kind: "error"; error: string };
type VersionAction = { kind: "play" | "download"; token: string };

export default function Catalog({ ov, onLinks, onLinksMany }: { ov: Overview; onLinks: (target: LinkTarget) => void; onLinksMany: (titles: BatchTitle[]) => void }) {
  const { t } = useTranslation();
  const [marked, setMarkedState] = useState(ticked);
  function mark(titles: BatchTitle[], on: boolean) {
    const next = new Map(ticked);
    for (const b of titles) on ? next.set(b.key, b) : next.delete(b.key);
    setMarkedState((ticked = next));
  }
  const [filters, setFilters] = useState<Filters>(saved.filters);
  const [page, setPage] = useState(saved.page);
  const [showFilters, setShowFilters] = useState(activeCount(saved.filters) > 0);
  const [facets, setFacets] = useState<CatalogFacets | null | undefined>(undefined);
  const [status, setStatus] = useState<Status>({ kind: "loading" });
  const [reload, setReload] = useState(0);
  const [message, setMessage] = useState<{ tone: "info" | "good" | "bad"; text: string } | null>(null);
  const [action, setAction] = useState<VersionAction | null>(null);
  const problem = useProblem();
  const topRef = useRef<HTMLDivElement>(null);

  const debounced = useDebounced(filters, 350);
  const req = useMemo(() => request(debounced, page), [debounced, page]);
  const joined = ov.coordinator_joined;

  useEffect(() => { saved = { filters, page }; }, [filters, page]);

  useEffect(() => {
    if (!joined) return;
    let live = true;
    catalog.facets().then((f) => live && setFacets(f)).catch(() => live && setFacets(null));
    return () => { live = false; };
  }, [joined, reload]);

  useEffect(() => {
    if (!joined) return;
    let live = true;
    setStatus((s) => (s.kind === "ready" ? s : { kind: "loading" }));
    catalog.browse(req)
      .then((data) => live && setStatus(data ? { kind: "ready", data, req } : { kind: "unsupported" }))
      .catch((e) => live && setStatus({ kind: "error", error: errorText(e) }));
    return () => { live = false; };
  }, [req, joined, reload]);

  function update(patch: Partial<Filters>) {
    setFilters((f) => ({ ...f, ...patch }));
    setPage(0);
  }

  async function play(v: CatalogBrowseVersion) {
    setAction({ kind: "play", token: v.preview });
    setMessage({ tone: "info", text: t("catalog.opening") });
    try {
      const r = await catalog.preview(v.preview);
      const text = r.player === "browser"
        ? t("upload.preview.browser", { url: r.url })
        : [t(`upload.preview.${r.player}`, { defaultValue: t("upload.preview.default") }), r.player === "default" && r.url ? t("upload.preview.stream", { url: r.url }) : ""].filter(Boolean).join(" ");
      setMessage({ tone: r.player === "default" || r.player === "browser" ? "info" : "good", text });
    } catch (e) {
      const raw = errorText(e);
      if (raw === "preview_expired") {
        setMessage({ tone: "info", text: t("catalog.expired") });
        setReload((n) => n + 1);
      } else if (raw === "preview_limit" || raw === "preview_unavailable" || raw === "catalog_unsupported") {
        setMessage({ tone: "bad", text: t(`catalog.${raw}`) });
      } else {
        setMessage({ tone: "bad", text: t("upload.preview.failed", { error: problem(raw) ?? raw }) });
      }
    } finally {
      setAction(null);
    }
  }

  async function downloadNzb(v: CatalogBrowseVersion) {
    setAction({ kind: "download", token: v.preview });
    setMessage({ tone: "info", text: t("catalog.downloading") });
    try {
      const result = await catalog.downloadNzb(v.preview);
      setMessage({ tone: result === "downloadSaved" ? "good" : "info", text: t(`catalog.${result}`) });
    } catch (e) {
      const raw = errorText(e);
      if (raw === "preview_expired") {
        setMessage({ tone: "info", text: t("catalog.downloadExpired") });
        setReload((n) => n + 1);
      } else if (raw === "preview_limit" || raw === "preview_unavailable" || raw === "catalog_unsupported") {
        setMessage({ tone: "bad", text: t(`catalog.downloadError.${raw}`) });
      } else {
        setMessage({ tone: "bad", text: t("catalog.downloadFailed", { error: problem(raw) ?? raw }) });
      }
    } finally {
      setAction(null);
    }
  }

  const data = status.kind === "ready" ? status.data : null;
  const loading = status.kind === "loading" || (status.kind === "ready" && req !== status.req);
  const pages = data ? Math.max(1, Math.ceil(data.total / PAGE_SIZE)) : 1;
  const active = activeCount(filters);

  return (
    <div ref={topRef} className="mx-auto flex w-full max-w-6xl flex-col gap-4 px-4 pt-5 pb-8 sm:px-6">
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="text-2xl font-bold tracking-tight">{t("catalog.title")}</h1>
          <p className="text-[13px] text-muted">
            {facets ? t("catalog.subtitleCount", { titles: facets.titles.toLocaleString(), versions: facets.versions.toLocaleString() }) : t("catalog.subtitle")}
          </p>
        </div>
      </header>

      {!joined ? (
        <Notice tone="info">{t("catalog.notJoined")}</Notice>
      ) : status.kind === "unsupported" ? (
        <Notice tone="warn">{t("catalog.unsupported")}</Notice>
      ) : (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <div className="relative min-w-[14rem] flex-1">
              <Search size={15} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
              <Input
                aria-label={t("catalog.search")}
                placeholder={t("catalog.search")}
                className="pl-9"
                value={filters.search}
                onChange={(e) => update({ search: e.target.value })}
              />
            </div>
            <Segmented
              value={filters.kind}
              onChange={(kind) => update({ kind })}
              options={[
                { value: null, label: t("catalog.kind.all") },
                { value: "movie", label: t("catalog.kind.movie"), icon: <Film size={14} /> },
                { value: "tv", label: t("catalog.kind.tv"), icon: <Tv size={14} /> },
              ]}
            />
            <select
              aria-label={t("catalog.sort.label")}
              className="h-10 rounded-xl border border-line bg-field px-3 text-sm"
              value={filters.sort}
              onChange={(e) => update({ sort: e.target.value as Filters["sort"] })}
            >
              {(["newest", "oldest", "largest", "smallest", "title", "year", "versions"] as const).map((s) => (
                <option key={s} value={s}>{t(`catalog.sort.${s}`)}</option>
              ))}
            </select>
            <Button variant="secondary" icon={<SlidersHorizontal size={15} />} onClick={() => setShowFilters((v) => !v)} aria-expanded={showFilters}>
              {active ? t("catalog.filtersActive", { count: active }) : t("catalog.filters")}
            </Button>
            {active > 0 && (
              <Button variant="ghost" icon={<RotateCcw size={15} />} onClick={() => { setFilters({ ...EMPTY, search: filters.search, sort: filters.sort }); setPage(0); }}>
                {t("catalog.clear")}
              </Button>
            )}
          </div>

          {showFilters && <FilterPanel filters={filters} facets={facets} update={update} />}
          {facets && !facets.complete && <Notice tone="info">{t("catalog.indexing")}</Notice>}
          {message && <Notice tone={message.tone}>{message.text}</Notice>}

          {status.kind === "error" ? (
            <Notice tone="bad" action={<Button variant="secondary" onClick={() => setReload((n) => n + 1)}>{t("catalog.retry")}</Button>}>
              {t("catalog.error", { error: problem(status.error) ?? status.error })}
            </Notice>
          ) : !data ? (
            <p className="flex items-center gap-2 py-10 text-sm text-muted" role="status"><Loader2 size={16} className="animate-spin" />{t("catalog.loading")}</p>
          ) : !data.titles.length ? (
            <p className="py-10 text-center text-sm text-muted">{active || filters.search ? t("catalog.emptyFiltered") : t("catalog.empty")}</p>
          ) : (
            <>
              <Pager page={page} pages={pages} total={data.total} loading={loading} onPage={setPage} />
              <div className="flex flex-wrap items-center gap-2">
                <Button variant="ghost" className="h-8 px-3 text-xs" onClick={() => mark(data.titles.flatMap((x) => batchOfCatalog(x) ?? []), true)}>{t("catalog.links.all")}</Button>
                {marked.size > 0 && (
                  <>
                    <Button variant="ghost" className="h-8 px-3 text-xs" onClick={() => setMarkedState((ticked = new Map()))}>{t("requests.links.none")}</Button>
                    <Button className="h-8 px-3 text-xs" icon={<Link2 size={14} />} onClick={() => onLinksMany([...marked.values()])}>{t("catalog.links.search", { count: marked.size })}</Button>
                  </>
                )}
              </div>
              <ul className={`flex flex-col gap-2 transition-opacity ${loading ? "opacity-60" : ""}`}>
                {data.titles.map((title) => (
                  <TitleCard key={`${title.kind}:${title.tmdb_id ?? ""}:${title.tvdb_id ?? ""}`} title={title} filters={req} action={action} onPlay={play} onDownload={downloadNzb} marked={marked} onMark={mark} onLinks={onLinks} />
                ))}
              </ul>
              <Pager page={page} pages={pages} total={data.total} loading={loading} onPage={(p) => { setPage(p); topRef.current?.scrollIntoView(); }} />
            </>
          )}
        </>
      )}
    </div>
  );
}

function Segmented<T extends string | null>({ value, onChange, options }: { value: T; onChange: (v: T) => void; options: { value: T; label: string; icon?: ReactNode }[] }) {
  return (
    <div className="inline-flex h-10 rounded-xl border border-line bg-field p-0.5" role="radiogroup">
      {options.map((o) => (
        <button
          key={String(o.value)}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          onClick={() => onChange(o.value)}
          className={`inline-flex items-center gap-1.5 rounded-[10px] px-3 text-sm ${value === o.value ? "bg-card font-medium text-ink shadow-sm" : "text-muted hover:text-ink"}`}
        >
          {o.icon}{o.label}
        </button>
      ))}
    </div>
  );
}

function FilterPanel({ filters, facets, update }: { filters: Filters; facets: CatalogFacets | null | undefined; update: (p: Partial<Filters>) => void }) {
  const { t } = useTranslation();
  const lang = (code: string) => t(`catalog.lang.${code}`, { defaultValue: code.toUpperCase() });
  const toggle = <K extends "resolutions" | "sources" | "hdr" | "video_codecs" | "audio_languages" | "subtitle_languages">(key: K, value: string) => {
    const list = filters[key];
    update({ [key]: list.includes(value) ? list.filter((v) => v !== value) : [...list, value] } as Partial<Filters>);
  };
  const chips = (key: "resolutions" | "sources" | "hdr" | "video_codecs" | "audio_languages" | "subtitle_languages", values: CatalogFacetValue[] | undefined, label?: (v: string) => string) => (
    <Chips values={values} selected={filters[key]} label={label} onToggle={(v) => toggle(key, v)} />
  );
  return (
    <div className="grid gap-x-6 gap-y-3 rounded-2xl border border-line bg-card p-4 text-sm sm:grid-cols-2">
      <Group label={t("catalog.f.resolution")}>{chips("resolutions", facets?.resolutions)}</Group>
      <Group label={t("catalog.f.source")}>{chips("sources", facets?.sources)}</Group>
      <Group label={t("catalog.f.hdr")}>{chips("hdr", facets?.hdr)}</Group>
      <Group label={t("catalog.f.video")}>{chips("video_codecs", facets?.video_codecs, (v) => v.toUpperCase())}</Group>
      <Group label={t("catalog.f.audio")}>{chips("audio_languages", facets?.audio_languages, lang)}</Group>
      <Group label={t("catalog.f.subtitles")}>{chips("subtitle_languages", facets?.subtitle_languages, lang)}</Group>
      <Group label={t("catalog.f.genre")} wide>
        <Chips
          values={facets?.genres.map((g) => ({ value: String(g.id), count: g.count, name: g.name }))}
          selected={filters.genres.map(String)}
          label={(v) => facets?.genres.find((g) => String(g.id) === v)?.name ?? v}
          onToggle={(v) => {
            const id = Number(v);
            update({ genres: filters.genres.includes(id) ? filters.genres.filter((g) => g !== id) : [...filters.genres, id] });
          }}
        />
      </Group>
      <Group label={t("catalog.f.year")}>
        <Range
          min={filters.year_min} max={filters.year_max}
          placeholderMin={facets?.year_min ? String(facets.year_min) : "1900"} placeholderMax={facets?.year_max ? String(facets.year_max) : String(new Date().getFullYear())}
          onChange={(year_min, year_max) => update({ year_min, year_max })}
        />
      </Group>
      <Group label={t("catalog.f.size")}>
        <Range min={filters.size_min} max={filters.size_max} placeholderMin="0" placeholderMax="100" unit="GB" onChange={(size_min, size_max) => update({ size_min, size_max })} />
      </Group>
      <Group label={t("catalog.f.review")}>
        <select className="h-9 w-full rounded-lg border border-line bg-field px-2" value={filters.review ?? ""} onChange={(e) => update({ review: (e.target.value || null) as Filters["review"] })}>
          <option value="">{t("catalog.review.any")}</option>
          {(["visible", "verified", "pending", "unavailable"] as const).map((r) => <option key={r} value={r}>{t(`catalog.review.${r}`)}</option>)}
        </select>
      </Group>
      <Group label={t("catalog.f.versions")}>
        <select className="h-9 w-full rounded-lg border border-line bg-field px-2" value={filters.versions ?? ""} onChange={(e) => update({ versions: (e.target.value || null) as Filters["versions"] })}>
          <option value="">{t("catalog.versionsFilter.any")}</option>
          <option value="single">{t("catalog.versionsFilter.single")}</option>
          <option value="multiple">{t("catalog.versionsFilter.multiple")}</option>
        </select>
      </Group>
      <label className="flex items-center gap-2 sm:col-span-2">
        <input type="checkbox" className="size-4 accent-violet-600" checked={filters.mine} onChange={(e) => update({ mine: e.target.checked })} />
        {t("catalog.f.mine")}
      </label>
    </div>
  );
}

function Group({ label, wide, children }: { label: string; wide?: boolean; children: ReactNode }) {
  return (
    <fieldset className={wide ? "sm:col-span-2" : undefined}>
      <legend className="mb-1.5 text-xs font-medium text-muted">{label}</legend>
      {children}
    </fieldset>
  );
}

function Chips({ values, selected, label, onToggle }: { values: CatalogFacetValue[] | undefined; selected: string[]; label?: (v: string) => string; onToggle: (v: string) => void }) {
  const { t } = useTranslation();
  const [all, setAll] = useState(false);
  if (values === undefined) return <p className="text-xs text-muted">{t("catalog.loadingFacets")}</p>;
  // Selected values stay visible even when the facet list no longer has them.
  const list = [...values, ...selected.filter((s) => !values.some((v) => v.value === s)).map((value) => ({ value, count: 0 }))];
  if (!list.length) return <p className="text-xs text-muted">—</p>;
  const shown = all ? list : list.filter((v, i) => i < 12 || selected.includes(v.value));
  return (
    <div className="flex flex-wrap gap-1.5">
      {shown.map((v) => {
        const on = selected.includes(v.value);
        return (
          <button
            key={v.value}
            type="button"
            aria-pressed={on}
            onClick={() => onToggle(v.value)}
            className={`rounded-full border px-2.5 py-1 text-xs ${on ? "border-violet-500 bg-violet-600 text-white" : "border-line bg-field text-ink hover:border-violet-400"}`}
          >
            {label ? label(v.value) : v.value}
            {v.count > 0 && <span className={on ? "ml-1 text-violet-100" : "ml-1 text-muted"}>{v.count.toLocaleString()}</span>}
          </button>
        );
      })}
      {list.length > shown.length && (
        <button type="button" className="px-1 text-xs text-violet-600 hover:underline dark:text-violet-400" onClick={() => setAll(true)}>
          {t("catalog.moreValues", { count: list.length - shown.length })}
        </button>
      )}
    </div>
  );
}

function Range({ min, max, placeholderMin, placeholderMax, unit, onChange }: { min: string; max: string; placeholderMin: string; placeholderMax: string; unit?: string; onChange: (min: string, max: string) => void }) {
  const { t } = useTranslation();
  const cls = "h-9 w-full rounded-lg border border-line bg-field px-2 text-sm";
  return (
    <div className="flex items-center gap-2">
      <input inputMode="decimal" aria-label={t("catalog.min")} className={cls} placeholder={placeholderMin} value={min} onChange={(e) => onChange(e.target.value, max)} />
      <span className="text-muted">–</span>
      <input inputMode="decimal" aria-label={t("catalog.max")} className={cls} placeholder={placeholderMax} value={max} onChange={(e) => onChange(min, e.target.value)} />
      {unit && <span className="text-xs text-muted">{unit}</span>}
    </div>
  );
}

function Pager({ page, pages, total, loading, onPage }: { page: number; pages: number; total: number; loading: boolean; onPage: (p: number) => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center justify-between gap-2 text-[13px] text-muted">
      <span className="flex items-center gap-2">
        {t("catalog.total", { count: total, total: total.toLocaleString() })}
        {loading && <Loader2 size={14} className="animate-spin" />}
      </span>
      <span className="flex items-center gap-1">
        <Button variant="ghost" className="h-8 px-2" disabled={page === 0} onClick={() => onPage(page - 1)} aria-label={t("catalog.prev")}><ChevronLeft size={16} /></Button>
        {t("catalog.page", { page: page + 1, pages })}
        <Button variant="ghost" className="h-8 px-2" disabled={page + 1 >= pages} onClick={() => onPage(page + 1)} aria-label={t("catalog.next")}><ChevronRight size={16} /></Button>
      </span>
    </div>
  );
}

const RESOLUTION_RANK: Record<string, number> = { "2160p": 4, "1440p": 3, "1080p": 2, "720p": 1 };
/** Inside a season: season packs first, then by episode, then the best resolution, then the newest. */
function byEpisode(a: CatalogBrowseVersion, b: CatalogBrowseVersion): number {
  const first = (v: CatalogBrowseVersion) => (v.episodes.length ? Math.min(...v.episodes) : 0);
  return first(a) - first(b)
    || (RESOLUTION_RANK[b.resolution ?? ""] ?? 0) - (RESOLUTION_RANK[a.resolution ?? ""] ?? 0)
    || b.published_at - a.published_at;
}
/** Seasons in order, specials (0) and versions with no season last. */
function bySeason(a: number | null, b: number | null): number {
  const key = (s: number | null) => (s === null ? 1_000_001 : s === 0 ? 1_000_000 : s);
  return key(a) - key(b);
}
/** Versions without repeats (by their preview token), keeping the first seen. */
function unique(versions: CatalogBrowseVersion[]): CatalogBrowseVersion[] {
  const seen = new Set<string>();
  return versions.filter((v) => !seen.has(v.preview) && (seen.add(v.preview), true));
}

type SeasonLoad = { versions: CatalogBrowseVersion[]; hasMore: boolean; status: "loading" | "idle" | "error" };

/**
 * One season of a series, folded like in «Peticiones». Opening it asks the
 * coordinator for that season's versions (the title's list comes newest
 * first, mixing seasons), shown by episode.
 */
function SeasonBlock({ title, season, known, filters, render, onLinks }: {
  onLinks: ((season: number) => void) | null;
  title: CatalogTitle;
  season: number | null;
  known: CatalogBrowseVersion[];
  filters: CatalogBrowseRequest;
  render: (v: CatalogBrowseVersion) => ReactNode;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [load, setLoad] = useState<SeasonLoad | null>(null);
  useEffect(() => { setLoad(null); }, [title]);

  async function fetchMore(offset: number) {
    if (season === null) return;
    setLoad((l) => ({ versions: l?.versions ?? [], hasMore: l?.hasMore ?? false, status: "loading" }));
    try {
      const r = await catalog.titleVersions({ kind: title.kind, tmdb_id: title.tmdb_id, tvdb_id: title.tvdb_id, season, offset, filters: { ...filters, page: 0 } });
      if (!r) { setLoad((l) => ({ versions: l?.versions ?? [], hasMore: l?.hasMore ?? false, status: "error" })); return; }
      setLoad((l) => ({ versions: [...(l?.versions ?? []), ...r.versions], hasMore: r.has_more, status: "idle" }));
    } catch {
      setLoad((l) => ({ versions: l?.versions ?? [], hasMore: l?.hasMore ?? false, status: "error" }));
    }
  }

  function toggle() {
    const next = !open;
    setOpen(next);
    if (next && !load && season !== null) void fetchMore(0);
  }

  const versions = unique([...(load?.versions ?? []), ...known]).sort(byEpisode);
  const count = load && load.status !== "error" && !load.hasMore ? versions.length : null;
  const name = season === null ? t("catalog.noSeason") : season === 0 ? t("catalog.specials") : t("catalog.season", { n: season });
  return (
    <li className="border-t border-line first:border-t-0">
      <div className="flex items-center gap-2">
      <button type="button" className="flex min-w-0 flex-1 items-center gap-2 py-2 text-left text-ink" onClick={toggle} aria-expanded={open}>
        {open ? <ChevronDown size={14} className="text-muted" /> : <ChevronRight size={14} className="text-muted" />}
        <span className="font-medium">{name}</span>
        <span className="text-muted">
          {count !== null ? t("catalog.versionCount", { count }) : t("catalog.versionsSeen", { count: versions.length })}
        </span>
        {load?.status === "loading" && <Loader2 size={13} className="animate-spin text-muted" />}
      </button>
      {onLinks && season !== null && <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Link2 size={13} />} aria-label={`${t("links.tab")}: ${name}`} onClick={() => onLinks(season)}>{t("links.tab")}</Button>}
      </div>
      {open && (
        <div className="pb-2 pl-5">
          <ul>{versions.map(render)}</ul>
          {load?.status === "error" && (
            <Button variant="secondary" className="mt-1 h-7 px-2 text-xs" onClick={() => void fetchMore(load.versions.length)}>{t("catalog.retry")}</Button>
          )}
          {load?.hasMore && load.status === "idle" && (
            <Button variant="secondary" className="mt-1 h-7 px-2 text-xs" onClick={() => void fetchMore(load.versions.length)}>{t("catalog.moreInSeason")}</Button>
          )}
        </div>
      )}
    </li>
  );
}

function TitleCard({ title, filters, action, onPlay, onDownload, marked, onMark, onLinks }: {
  marked: Map<string, BatchTitle>;
  onMark: (titles: BatchTitle[], on: boolean) => void;
  onLinks: (target: LinkTarget) => void;
  title: CatalogTitle;
  filters: CatalogBrowseRequest;
  action: VersionAction | null;
  onPlay: (v: CatalogBrowseVersion) => void;
  onDownload: (v: CatalogBrowseVersion) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [extra, setExtra] = useState<CatalogBrowseVersion[]>([]);
  const [more, setMore] = useState<"idle" | "loading" | "error">("idle");
  // A new page of results is a new title list: drop what was loaded for the old one.
  useEffect(() => { setExtra([]); setMore("idle"); }, [title]);
  const versions = [...title.versions, ...extra];
  const hasMore = versions.length < title.version_count;
  const [failed, setFailed] = useState<string | null>(null);
  const batch = batchOfCatalog(title);
  const src = poster(title.poster_path);
  const img = src !== failed ? src : null;
  const qualities = [...new Set(title.versions.map((v) => [v.resolution, v.hdr].filter(Boolean).join(" ")).filter(Boolean))].slice(0, 4);
  const seasons = title.kind === "tv" ? [...new Set(versions.map((v) => v.season).filter((s): s is number => s !== null))].sort(bySeason) : [];
  // a series by season (like «Peticiones»); a film as it comes
  const groups = title.kind === "tv" ? [...new Set(versions.map((v) => v.season))].sort(bySeason) : [];

  const renderVersion = (v: CatalogBrowseVersion) => (
    <VersionDetails key={v.preview} version={v} className={v.matches ? "" : "opacity-60"}>
      <div className="flex flex-wrap items-center gap-2 pt-1">
        <Button variant="secondary" className="h-7 px-2 text-xs" icon={<Play size={13} />} loading={action?.kind === "play" && action.token === v.preview} disabled={!!action || v.publication.unavailable} onClick={() => onPlay(v)}>
          {t("catalog.play")}
        </Button>
        <Button variant="secondary" className="h-7 px-2 text-xs" icon={<Download size={13} />} loading={action?.kind === "download" && action.token === v.preview} disabled={!!action || v.publication.unavailable} onClick={() => onDownload(v)}>
          {t("catalog.downloadNzb")}
        </Button>
        {v.files > 1 && <span>{t("catalog.files", { count: v.files })}</span>}
        {v.mine && <span className="rounded-full bg-emerald-100 px-2 py-0.5 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-200">{t("catalog.mine")}</span>}
        {!v.matches && <span>{t("catalog.noMatch")}</span>}
      </div>
    </VersionDetails>
  );

  async function loadMore() {
    setMore("loading");
    try {
      const r = await catalog.titleVersions({ kind: title.kind, tmdb_id: title.tmdb_id, tvdb_id: title.tvdb_id, offset: versions.length, filters: { ...filters, page: 0 } });
      if (!r) { setMore("error"); return; }
      setExtra((e) => [...e, ...r.versions]);
      setMore("idle");
    } catch {
      setMore("error");
    }
  }

  return (
    <li className="rounded-2xl border border-line bg-card">
      <div className="flex items-start">
      {/* a title without TMDB number cannot be looked for */}
      <label className="flex self-stretch py-3 pl-3"><input type="checkbox" className="mt-1 h-4 w-4 accent-violet-600" disabled={!batch} checked={!!batch && marked.has(batch.key)} aria-label={t("requests.links.mark", { name: title.title ?? t("catalog.untitled") })} onChange={(e) => batch && onMark([batch], e.target.checked)} /></label>
      <button type="button" className="flex min-w-0 flex-1 items-start gap-3 p-3 text-left" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        {img
          ? <img src={img} alt="" onError={() => setFailed(img)} referrerPolicy="no-referrer" loading="lazy" className="h-[72px] w-12 shrink-0 rounded-md bg-field object-cover" />
          : <span className="flex h-[72px] w-12 shrink-0 items-center justify-center rounded-md bg-field text-muted">{title.kind === "tv" ? <Tv size={18} /> : <Film size={18} />}</span>}
        <span className="min-w-0 flex-1">
          <span className="block truncate font-medium text-ink">
            {title.title ?? t("catalog.untitled")}
            {title.year ? <span className="font-normal text-muted"> ({title.year})</span> : null}
          </span>
          <span className="mt-0.5 block text-xs text-muted">
            {[
              t(`catalog.kind.${title.kind}`),
              title.genres.slice(0, 3).join(", "),
              seasons.length ? t("catalog.seasons", { list: seasons.join(", ") }) : null,
            ].filter(Boolean).join(" · ")}
          </span>
          <span className="mt-1 flex flex-wrap items-center gap-1.5 text-xs">
            <span className="rounded-full bg-violet-100 px-2 py-0.5 font-medium text-violet-800 dark:bg-violet-950 dark:text-violet-200">
              {t("catalog.versionCount", { count: title.version_count })}
            </span>
            {title.matching_count < title.version_count && (
              <span className="text-muted">{t("catalog.matching", { count: title.matching_count })}</span>
            )}
            {qualities.map((q) => <span key={q} className="rounded-full border border-line px-2 py-0.5 text-muted">{q}</span>)}
          </span>
        </span>
        <ChevronRight size={16} className={`mt-1 shrink-0 text-muted transition-transform ${open ? "rotate-90" : ""}`} />
      </button>
      </div>
      {open && (
        <div className="border-t border-line px-3 pb-3 text-xs text-muted">
          {batch && (
            <div className="flex justify-end pt-2">
              <Button variant="secondary" className="h-8 px-3 text-xs" icon={<Link2 size={14} />} onClick={() => onLinks({ kind: batch.kind, tmdbId: batch.tmdbId! })}>{t("links.tab")}</Button>
            </div>
          )}
          {title.kind === "tv" ? (
            <ul>
              {groups.map((g) => (
                <SeasonBlock key={g ?? "none"} title={title} season={g} known={versions.filter((v) => v.season === g)} filters={filters} render={renderVersion} onLinks={batch && ((s) => onLinks({ kind: "series", tmdbId: batch.tmdbId!, season: s }))} />
              ))}
            </ul>
          ) : (
            <ul>{versions.map(renderVersion)}</ul>
          )}
          {hasMore && (
            <Button variant="secondary" className="mt-1 h-7 px-2 text-xs" loading={more === "loading"} onClick={() => void loadMore()}>
              {more === "error" ? t("catalog.retry") : t("catalog.moreVersions", { count: title.version_count - versions.length })}
            </Button>
          )}
        </div>
      )}
    </li>
  );
}
