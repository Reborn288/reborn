// What is looked for, one title or several: for each film or episode the best
// version is chosen, and all of them are sent to «Subir» together.
import { Check, ChevronDown, ChevronRight, Copy, Download, Link2, ListVideo, Magnet, Search, Send, Square, X, Zap } from "lucide-react";
import { Fragment, type ReactNode, useEffect, useReducer, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Notice } from "../components/ui";
import { webUi, links, requests, type CatalogTitle, type LinkDirect, type LinkSheet, type LinkVersion, type TitleGroup } from "../lib/ipc";
import { accepts, asked, askable, type BatchTitle, better, choose, fulfilled, type Goal, goalsOf, type Mode, type SearchFilter, sendable } from "../lib/linkGoals";
import { copyText, directOf, forget, playlist, prepare, saveText } from "../lib/linkTools";
import { AskFirst, chip, DirectLine, missedNames, OptionRow, Poster, SearchOptions, Tick, tone, useLinksError, useSearchOptions, useStored, VersionTags } from "./linksShared";
import { cx } from "./MediaRenamer";

type Stage = "waiting" | "sheet" | "searching" | "checking" | "done" | "stopped" | "failed";
interface Row {
  title: BatchTitle;
  sheet: LinkSheet | null;
  goals: Goal[];
  stage: Stage;
  error?: string;
  missed: string[];
  sent?: { ok: boolean; text: string };
  open?: boolean;
}

const MAX_EPISODES = 400;
const PARALLEL = 4;
/** What the backend takes in one go. */
const MAX_SEND = 60;
const CHECK_STEP = 40;
/** How many versions of each episode are asked about, a few at a time. */
const CHECK_ROUNDS = [1, 2, 4];

export const batchOf = (g: TitleGroup): BatchTitle => ({
  key: `${g.type}:${g.tmdb_id}`, kind: g.type, tmdbId: g.tmdb_id, name: g.title ?? `TMDB ${g.tmdb_id}`, year: g.year ? String(g.year) : "", poster: g.poster, requests: g.requests,
});

const POSTERS = "https://image.tmdb.org/t/p/w154";
export const batchOfCatalog = (c: CatalogTitle): BatchTitle | null => c.tmdb_id === null ? null : {
  key: `${c.kind === "tv" ? "series" : "movie"}:${c.tmdb_id}`, kind: c.kind === "tv" ? "series" : "movie", tmdbId: c.tmdb_id, name: c.title ?? `TMDB ${c.tmdb_id}`, year: c.year ? String(c.year) : "",
  poster: c.poster_path && (c.poster_path.startsWith("https://image.tmdb.org/") ? c.poster_path : /^\/[\w.-]+$/.test(c.poster_path) ? POSTERS + c.poster_path : null),
};

/** Where the titles were ticked; `null`: a title already open. */
export type BatchOrigin = "requests" | "catalog" | null;

// kept while the app is open, so going to «Subir» and back loses nothing
let saved: Row[] = [];
let savedFrom: BatchOrigin = "requests";
export const savedBatch = () => saved.length;
export const savedOrigin = () => savedFrom;
export const forgetBatch = () => { saved = []; };

const newRow = (title: BatchTitle): Row => ({ title, sheet: null, goals: [], stage: "waiting", missed: [] });
const code = (g: Goal) => (g.season === null ? "" : `${g.season}x${String(g.episode).padStart(2, "0")}`);
const directFor = (g: Goal) => (g.chosen && g.direct?.id === g.chosen.id ? g.direct : null);
const small = "!h-7 !rounded-lg !px-2 text-xs";
const iconOnly = "!h-7 w-8 !rounded-lg !px-0";

export function LinksBatch({ titles, origin, onBack, onOpen, onUpload }: { titles: BatchTitle[] | null; origin: BatchOrigin; onBack: () => void; onOpen?: (t: BatchTitle) => void; onUpload: () => void }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const options = useSearchOptions(origin !== null);
  const [batchMode, setMode] = useStored<Mode>("batchMode", "magnets");
  // an open title offers both ways of sending, so any version will do
  const mode: Mode = origin ? batchMode : "directs";
  const [take, setTake] = useStored("batchTake", true);
  const [directNow, setDirectNow] = useStored("batchDirect", false);
  const direct = origin ? mode === "directs" : directNow;
  // from the catalog the point is usually what is missing; an open title says «whole»
  const [skipHave, setSkipHave] = useStored(origin ? "skipHave" : "skipHaveOne", origin !== null);
  const [rows] = useState<Row[]>(() => {
    if (!titles) return saved;
    const old = new Map(saved.map((r) => [r.title.key, r]));
    return titles.map((x) => {
      const had = origin ? old.get(x.key) : undefined;
      return had && JSON.stringify([had.title.only, !had.title.requests]) === JSON.stringify([x.only, !x.requests]) ? { ...had, title: x } : newRow(x);
    });
  });
  useEffect(() => {
    if (origin) [saved, savedFrom] = [rows, origin];
  }, [origin, rows]);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [busy, setBusy] = useState<"search" | "direct" | "send" | null>(null);
  /** Waiting for a yes before giving addresses to another program. */
  const [asking, setAsking] = useState(false);
  const [progress, setProgress] = useState("");
  const stop = useRef({ on: false });
  useEffect(() => () => { stop.current.on = true; }, []);

  const { filter, providers, anyLanguage } = options;
  const goals = rows.flatMap((r) => r.goals);
  /** Whether what was chosen can be sent in this way right now. */
  const goes = (g: Goal, how: Mode) => g.chosen !== null && sendable(g.chosen, how) && (how === "magnets" || directFor(g) !== null);
  const ready = rows.filter((r) => r.goals.some((g) => goes(g, mode)));

  // the filters also apply to what was already found
  const key = JSON.stringify(filter);
  useEffect(() => {
    if (busy) return;
    for (const g of goals) if (g.searched) choose(g, filter, mode);
    redraw();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, mode]);

  async function searchOne(row: Row, halt: { on: boolean }) {
    row.stage = "sheet";
    redraw();
    const { title } = row;
    if (title.requests && title.tmdbId) {
      const fresh = await requests.title(title.kind, title.tmdbId).catch(() => null);
      if (fresh) title.requests = fresh.requests;
    }
    row.sheet = title.sheet ?? await links.title(`tmdb:${title.tmdbId}`, title.kind);
    const list = goalsOf(title, row.sheet, skipHave);
    if (!list.length) throw title.requests ? "links_nothing_asked" : skipHave ? "links_nothing_missing" : "links_nothing_out";
    if (list.length > MAX_EPISODES) throw "links_too_many_episodes";
    for (const g of list) if (g.problem) g.problem = errorOf(g.problem);
    row.goals = list;
    row.stage = "searching";
    redraw();
    const missed = new Set<string>();
    let next = 0;
    await Promise.all(Array.from({ length: PARALLEL }, async () => {
      while (next < list.length && !halt.on) {
        const g = list[next++]!;
        if (g.searched) continue;
        try {
          const r = await links.versions({ id: row.sheet!.id, kind: title.kind, season: g.season, episode: g.episode, tmdb_id: row.sheet!.tmdb_id ?? title.tmdbId, tmdb: g.tmdb, any_language: anyLanguage, providers });
          g.versions = r.versions;
          r.failed.forEach((name) => missed.add(name));
        } catch (e) {
          g.problem = errorOf(e);
        }
        g.searched = true;
        choose(g, filter, mode);
        redraw();
      }
    }));
    // the one with its reason is enough
    row.missed = [...missed].filter((name) => ![...missed].some((other) => other.startsWith(`${name}:`)));
    if (halt.on) return;
    row.stage = "checking";
    redraw();
    // the best first, and more only where it was not there: each question adds a torrent to the account for a moment
    for (const n of CHECK_ROUNDS) {
      const ids = list.flatMap((g) => better(g, filter, mode).slice(0, n).map((v) => v.id));
      for (let i = 0; i < ids.length && !halt.on; i += CHECK_STEP) {
        const found = await links.check(ids.slice(i, i + CHECK_STEP));
        for (const g of list) {
          g.versions = g.versions.map((v) => (v.id in found ? { ...v, cached: found[v.id]! } : v));
          choose(g, filter, mode);
        }
        redraw();
      }
    }
  }

  async function search() {
    const halt = (stop.current = { on: false });
    setBusy("search");
    for (const r of rows) Object.assign(r, { error: undefined, sent: undefined, ...newRow(r.title) });
    let n = 0;
    for (const row of rows) {
      if (halt.on) break;
      setProgress(t("links.batch.titleOf", { n: ++n, total: rows.length }));
      try {
        await searchOne(row, halt);
        row.stage = halt.on ? "stopped" : "done";
      } catch (e) {
        row.stage = "failed";
        row.error = errorOf(e);
        // what was found stays, but nothing is known to be ready
        for (const g of row.goals) choose(g, filter, mode);
      }
      redraw();
    }
    for (const r of rows) if (r.stage === "waiting") r.stage = "stopped";
    setProgress(halt.on ? t("links.batch.stopped") : t("links.batch.found", { n: rows.filter((r) => r.goals.some((g) => g.chosen)).length, total: rows.length }));
    if (!halt.on && direct) await directs(halt);
    setBusy(null);
  }

  /** The address of each chosen version that has none yet. */
  async function directs(halt: { on: boolean }) {
    const list = rows.flatMap((r) => r.goals).filter((g) => g.chosen && g.chosen.cached !== false && g.direct?.id !== g.chosen.id);
    let n = 0;
    for (const g of list) {
      if (halt.on) break;
      setProgress(t("links.direct.getting", { n: ++n, total: list.length }));
      const { id } = g.chosen!;
      g.doing = true;
      redraw();
      try {
        g.direct = { ...await directOf(g.chosen!), id };
        g.problem = undefined;
      } catch (e) {
        g.problem = errorOf(e);
      }
      g.doing = false;
      redraw();
    }
  }
  const nameOf = (row: Row, g: Goal) => [row.title.name, code(g), g.season !== null && g.name].filter(Boolean).join(" ");
  const fileName = rows.length === 1 ? rows[0]!.title.name : t("links.batch.file");

  async function useDirects(how: "copy" | "m3u" | "txt") {
    const halt = (stop.current = { on: false });
    setBusy("direct");
    await directs(halt);
    setBusy(null);
    if (halt.on) return setProgress(t("links.batch.stopped"));
    const list = rows.flatMap((r) => r.goals.flatMap((g) => { const d = directFor(g); return d ? [{ name: nameOf(r, g), url: d.url }] : []; }));
    if (!list.length) return setProgress(t("links.direct.none"));
    const text = list.map((d) => d.url).join("\n");
    const without = goals.filter((g) => g.chosen).length - list.length;
    if (how === "m3u") saveText(`${fileName}.m3u`, playlist(list));
    if (how === "txt") saveText(`${fileName} - directos.txt`, `${text}\n`);
    // after a long wait the browser may refuse to copy without another click
    const ok = how !== "copy" || await copyText(text);
    setProgress(ok ? t("links.direct.done", { count: list.length }) + (without ? ` ${t("links.direct.without", { count: without })}` : "") : t("links.copyFailed"));
  }

  async function useMagnets(how: "copy" | "txt") {
    const ids = goals.flatMap((g) => (g.chosen?.torrent ? [g.chosen.id] : []));
    try {
      const all = Object.values(await links.magnets(ids));
      // the episodes of a pack share its magnet
      const list = [...new Map(all.map((m) => [m.split("&")[0], m])).values()];
      if (how === "txt") saveText(`${fileName} - magnets.txt`, `${list.join("\n")}\n`);
      setProgress(how === "txt" || await copyText(list.join("\n")) ? t("links.magnets.done", { count: list.length }) : t("links.copyFailed"));
    } catch (e) {
      setProgress(errorOf(e));
    }
  }

  async function send(how: Mode) {
    setBusy("send");
    if (!origin && how === "directs") await directs(stop.current = { on: false });
    let good = 0;
    let n = 0;
    const ready = rows.filter((r) => r.goals.some((g) => goes(g, how)));
    if (!ready.length) setProgress(t("links.direct.none"));
    for (const row of ready) {
      setProgress(t("links.batch.sending", { n: ++n, total: ready.length }));
      const parts: string[] = [];
      let added = 0;
      let identified = 0;
      let unsure = 0;
      const failed: string[] = [];
      const skipped: string[] = [];
      const chosen: LinkVersion[] = [];
      for (const v of new Map(row.goals.flatMap((g) => (g.chosen && goes(g, how) ? [[g.chosen.id, g.chosen] as const] : []))).values()) {
        try {
          await prepare(v);
          chosen.push(v);
        } catch (e) {
          failed.push(errorOf(e));
        }
      }
      try {
        for (let i = 0; i < chosen.length; i += MAX_SEND) {
          const r = await links.send(chosen.slice(i, i + MAX_SEND).map((v) => v.id), row.title.kind, row.sheet!.tmdb_id ?? row.title.tmdbId);
          added += r.added;
          identified += r.identified;
          unsure += r.unsure;
          skipped.push(...r.skipped);
          for (const g of row.goals) if (g.chosen && r.sent.includes(g.chosen.id)) g.sent = true;
          for (const v of chosen) if (r.failed.some(([id]) => id === v.id)) forget(v);
          failed.push(...r.failed.map(([, e]) => errorOf(e)));
        }
      } catch (e) {
        failed.push(errorOf(e));
      }
      parts.push(t("links.batch.added", { count: added }));
      if (identified < added) parts.push(t("links.identify"));
      if (unsure) parts.push(t("links.unsure", { count: unsure }));
      if (skipped.length) parts.push(t("links.batch.skipped", { names: skipped.join(", ") }));
      for (const why of new Set(failed)) parts.push(`${failed.filter((f) => f === why).length} × ${why}`);
      if (added && take && row.title.requests && row.title.tmdbId) {
        const { only, season } = row.title;
        const pending = row.title.requests.filter((r) => r.status === "pending" && (!only || only.ids.includes(r.id)) && (season === undefined || r.season === season));
        const mine = fulfilled(row.title, row.goals, pending);
        try {
          if (mine.ids.length || mine.episodes.length) {
            await requests.setStatusMany(mine.ids, "in_progress", mine.episodes.length ? { tmdbId: row.title.tmdbId, episodes: mine.episodes.map(([s, episode]) => ({ season: s, episode })) } : undefined);
            for (const r of row.title.requests) if (mine.ids.includes(r.id)) r.status = "in_progress";
            parts.push(t("links.batch.taken", { count: mine.ids.length + mine.episodes.length }));
          }
          if (mine.left) parts.push(t("links.batch.left", { count: mine.left }));
        } catch {
          parts.push(t("links.batch.notTaken"));
        }
      }
      if (added) good++;
      row.sent = { ok: added > 0, text: parts.join(" · ") };
      redraw();
    }
    if (ready.length) setProgress(t("links.batch.sentAll", { n: good, total: ready.length }));
    setBusy(null);
  }

  function remove(row: Row) {
    rows.splice(rows.indexOf(row), 1);
    redraw();
    if (!rows.length) onBack();
  }

  const working = busy === "search" || busy === "direct";
  const chosen = goals.filter((g) => g.chosen);
  const torrents = chosen.filter((g) => g.chosen!.torrent).length;
  const forMagnets = chosen.filter((g) => goes(g, "magnets")).length;
  const withDirect = chosen.filter(directFor).length;
  const whole = rows.some((r) => !r.title.requests && r.title.kind === "series" && r.title.episode === undefined);
  const act = "h-8 px-3 text-xs";
  const ways = chosen.length > 0 && (
    <div className="grid gap-3 md:grid-cols-2">
      <section className="space-y-1.5 rounded-xl border border-line bg-card px-4 py-3">
        <h3 className="flex items-center gap-2 text-sm font-semibold"><Link2 size={15} />{t("links.direct.title")}<span className="ml-auto text-xs font-normal text-muted">{t("links.direct.count", { n: withDirect, total: chosen.length })}</span></h3>
        <p className="text-xs text-muted">{t("links.direct.hint")}</p>
        <p className="text-xs text-amber-700 dark:text-amber-400">{t("links.direct.warning")}</p>
        <div className="flex flex-wrap gap-2">
          <Button variant="secondary" className={act} icon={<Copy size={13} />} disabled={busy !== null} onClick={() => useDirects("copy")}>{t("links.copyAll")}</Button>
          {webUi() && <Button variant="secondary" className={act} icon={<ListVideo size={13} />} disabled={busy !== null} onClick={() => setAsking(true)}>{t("links.direct.m3u")}</Button>}
          {webUi() && <Button variant="secondary" className={act} icon={<Download size={13} />} disabled={busy !== null} onClick={() => useDirects("txt")}>{t("links.txt")}</Button>}
          {!origin && <Button className={act} icon={<Send size={13} />} disabled={busy !== null} onClick={() => send("directs")}>{t("links.send")}</Button>}
        </div>
      </section>
      <section className="space-y-1.5 rounded-xl border border-line bg-card px-4 py-3">
        <h3 className="flex items-center gap-2 text-sm font-semibold"><Magnet size={15} />{t("links.magnets.title")}<span className="ml-auto text-xs font-normal text-muted">{t("links.magnets.count", { n: forMagnets, total: chosen.length })}</span></h3>
        <p className="text-xs text-muted">{t("links.magnets.hint")}</p>
        <div className="flex flex-wrap gap-2">
          <Button variant="secondary" className={act} icon={<Copy size={13} />} disabled={busy !== null || !torrents} onClick={() => useMagnets("copy")}>{t("links.copyAll")}</Button>
          {webUi() && <Button variant="secondary" className={act} icon={<Download size={13} />} disabled={busy !== null || !torrents} onClick={() => useMagnets("txt")}>{t("links.txt")}</Button>}
          {!origin && <Button className={act} icon={<Send size={13} />} disabled={busy !== null || !forMagnets} onClick={() => send("magnets")}>{t("links.send")}</Button>}
        </div>
      </section>
    </div>
  );
  const line = { busy: busy !== null, filter, mode, max: options.max, redraw };
  return (
    <>
      <section className="space-y-1 rounded-2xl border border-line bg-card px-4 py-3 shadow-card">
        {origin && (
          <div className="flex items-center gap-3 pb-1">
            <h2 className="flex-1 text-[15px] font-semibold">{t("links.batch.title", { count: rows.length })}</h2>
            <Button variant="secondary" className={act} disabled={busy !== null} onClick={onBack}>{t(origin === "catalog" ? "links.batch.backCatalog" : "links.batch.back")}</Button>
          </div>
        )}
        <SearchOptions options={options} disabled={busy !== null} sources={origin !== null} more={!origin &&
          <OptionRow label={t("links.whenSearching")}><Tick checked={directNow} onChange={setDirectNow} label={t("links.direct.now")} /></OptionRow>
        }>{whole && <Tick checked={skipHave} onChange={setSkipHave} label={t("links.batch.skipHave")} />}</SearchOptions>
        {origin && (
          <OptionRow label={t("links.batch.what")}>
            {(["magnets", "directs"] as const).map((m) => (
              <label key={m} className="flex items-center gap-2">
                <input type="radio" name="what-to-send" className="h-4 w-4 accent-violet-600" checked={mode === m} disabled={busy !== null} onChange={() => setMode(m)} />
                <span className="text-ink">{t(`links.batch.mode.${m}`)}</span>
                <span className="text-xs">{t(`links.batch.modeHint.${m}`)}</span>
              </label>
            ))}
          </OptionRow>
        )}
        <div className="flex flex-wrap items-center gap-2 pt-1">
          {working
            ? <Button variant="secondary" className="h-9" icon={<Square size={14} />} onClick={() => { stop.current.on = true; setProgress(t("links.batch.stopping")); }}>{t("links.batch.stop")}</Button>
            : <Button className="h-9" icon={<Search size={15} />} disabled={busy !== null || !providers.length} onClick={search}>{t("links.batch.search")}</Button>}
          {origin && <Button variant="secondary" className="h-9" icon={<Send size={15} />} loading={busy === "send"} disabled={busy !== null || !ready.length} onClick={() => send(mode)}>{t("links.send")}{ready.length > 0 && ` (${ready.length})`}</Button>}
          {rows.some((r) => r.title.requests) && <span className="text-[13px] text-muted"><Tick checked={take} onChange={setTake} label={t("links.batch.take")} /></span>}
          <span className="text-[13px] text-muted" role="status">{progress}</span>
        </div>
        {chosen.some((g) => g.chosen!.cached !== true) && <p className="text-xs text-muted">{t("links.notReadyHint")}</p>}
        {origin && <p className="text-xs text-muted">{t(origin === "requests" ? "links.batch.hint" : "links.batch.hintSeries")}</p>}
      </section>

      {origin ? ways && (
        <details className="text-[13px] text-muted">
          <summary className="cursor-pointer px-1 hover:text-ink">{t("links.batch.otherWays")}</summary>
          <div className="mt-2 text-ink">{ways}</div>
        </details>
      ) : ways}

      {rows.some((r) => r.sent?.ok) && <Notice tone="good" action={<Button variant="secondary" className={act} onClick={onUpload}>{t("links.goUpload")}</Button>}>{t("links.batch.review")}</Notice>}

      {origin
        ? <ul className="space-y-2">{rows.map((row) => <BatchRow key={row.title.key} row={row} onRemove={() => remove(row)} onOpen={onOpen && (() => onOpen(row.title))} {...line} />)}</ul>
        : rows.map((row) => <Found key={row.title.key} row={row} {...line} />)}
      {asking && <AskFirst onYes={() => void useDirects("m3u")} onClose={() => setAsking(false)} />}
    </>
  );
}

interface LineProps { busy: boolean; filter: SearchFilter; mode: Mode; max: number; redraw: () => void }

function stateOf(row: Row, t: ReturnType<typeof useTranslation>["t"]) {
  const found = row.goals.filter((g) => g.chosen).length;
  const searched = row.goals.filter((g) => g.searched).length;
  const finished = row.stage === "done" || row.stage === "stopped";
  const text = row.stage === "failed" ? row.error!
    : finished && row.goals.length ? (row.title.kind === "series" ? t("links.batch.episodesFound", { n: found, total: row.goals.length }) : t(found ? "links.batch.filmFound" : "links.batch.noneOne"))
      : row.stage === "searching" ? t("links.batch.searchingN", { n: searched, total: row.goals.length })
        : t(`links.batch.stage.${row.stage}`);
  const bad = row.stage === "failed" || (finished && row.goals.length > 0 && !found);
  return { text, color: bad ? "text-red-600 dark:text-red-400" : finished && found ? "text-emerald-700 dark:text-emerald-400" : "text-muted" };
}

/** What was asked for of a series: `T1·E3, E4`. */
function partsOf({ requests: all, only }: BatchTitle, t: ReturnType<typeof useTranslation>["t"]): string {
  const open = all?.filter((r) => asked(r) && (!only || only.ids.includes(r.id))) ?? [];
  if (open.some((r) => r.season === null)) return t("links.batch.wholeSeries");
  const seasons = new Map<number, Set<number> | null>();
  for (const [s, e] of [...open.map((r) => [r.season!, r.episode] as const), ...(only?.episodes ?? [])]) {
    const had = seasons.get(s);
    seasons.set(s, e === null || had === null ? null : new Set([...(had ?? []), e]));
  }
  return [...seasons].sort((a, b) => a[0] - b[0]).map(([s, list]) => {
    const name = s === 0 ? t("links.batch.specials") : `T${s}`;
    if (!list) return name;
    const all = [...list].sort((a, b) => a - b).map((e) => `E${e}`);
    return `${name}·${all.slice(0, 8).join(", ")}${all.length > 8 ? "…" : ""}`;
  }).join(" · ");
}

const Sent = ({ row, className }: { row: Row; className?: string }) => row.sent
  ? <p className={cx("px-3.5 py-1.5 text-xs", className, row.sent.ok ? "text-emerald-700 dark:text-emerald-400" : "text-red-600 dark:text-red-400")}>{row.sent.text}</p>
  : null;

/** One of several titles, with a line for each of its episodes. */
function BatchRow({ row, onRemove, onOpen, ...line }: LineProps & { row: Row; onRemove: () => void; onOpen?: () => void }) {
  const { t } = useTranslation();
  const { title } = row;
  const open = row.open ?? row.goals.some((g) => g.searched);
  const state = stateOf(row, t);
  const parts = title.kind === "series" ? partsOf(title, t) : "";
  const count = row.goals.filter((g) => (line.mode === "directs" ? directFor(g) : g.chosen && sendable(g.chosen, "magnets"))).length;
  return (
    <li className="overflow-hidden rounded-xl border border-line bg-card">
      <div className="flex items-center gap-3 px-3.5 py-2">
        <Poster id={row.sheet?.id ?? ""} src={title.poster ?? row.sheet?.poster} kind={title.kind} className="h-14 w-10" />
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-medium">{title.name} {title.year && <span className="font-normal text-muted">({title.year})</span>}</div>
          <div className="flex flex-wrap gap-x-3 text-xs">
            {parts && <span className="text-muted">{parts}</span>}
            <span className={state.color}>{state.text}{count > 0 && ` · ${t(`links.batch.${line.mode}`, { count })}`}</span>
          </div>
          {row.missed.length > 0 && <div className="text-xs text-muted">{t("links.failed", { names: missedNames(row.missed, t) })}</div>}
        </div>
        {onOpen && <Button variant="secondary" className={small} disabled={line.busy} onClick={onOpen}>{t("links.batch.open")}</Button>}
        <Button variant="secondary" className={iconOnly} icon={<X size={14} />} disabled={line.busy} aria-label={t("links.batch.remove", { name: title.name })} title={t("links.batch.remove", { name: title.name })} onClick={onRemove} />
      </div>
      {row.goals.length > 0 && (
        <div className="border-t border-line pb-1">
          <button type="button" aria-expanded={open} className="flex w-full items-center gap-1 px-3.5 pt-1.5 pb-0.5 text-left text-xs text-muted hover:text-ink" onClick={() => { row.open = !open; line.redraw(); }}>
            {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}{t("links.batch.chosen")}
          </button>
          {open && <ul>{row.goals.map((g) => <GoalLine key={code(g)} goal={g} series={title.kind === "series"} checking={row.stage === "checking"} brief {...line} />)}</ul>}
        </div>
      )}
      <Sent row={row} className="border-t border-line" />
    </li>
  );
}

/** An open title: a box for each episode, by seasons. */
function Found({ row, ...line }: LineProps & { row: Row }) {
  const { t } = useTranslation();
  const state = stateOf(row, t);
  const series = row.title.kind === "series";
  if (row.stage === "waiting") return null;
  return (
    <div className="space-y-2">
      {(series || !row.goals.length) && <p className={cx("text-[13px]", state.color)}>{state.text}</p>}
      {row.missed.length > 0 && <Notice tone="warn">{t("links.failed", { names: missedNames(row.missed, t) })}</Notice>}
      <Sent row={row} className="rounded-xl border border-line bg-card" />
      <ul className="space-y-2">
        {row.goals.map((g, i) => (
          <Fragment key={code(g)}>
            {series && g.season !== row.goals[i - 1]?.season && <li className="pt-2 text-[15px] font-semibold">{g.season === 0 ? t("requests.specials") : t("requests.season", { s: g.season })}</li>}
            <GoalLine goal={g} series={series} checking={row.stage === "checking"} name={series ? undefined : row.title.name} {...line} />
          </Fragment>
        ))}
      </ul>
    </div>
  );
}

/** An episode or a film: the chosen version, and the others when asked for. */
function GoalLine({ goal: g, series, checking, brief, name, busy, filter, mode, max, redraw }: LineProps & { goal: Goal; series: boolean; checking: boolean; brief?: boolean; name?: string }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const [asking, setAsking] = useState(false);
  const v = g.chosen;
  const good = g.versions.filter((x) => accepts(x, filter));
  const others = good.filter((x) => x.id !== v?.id);
  const listed = others.slice(0, max);
  const unknown = listed.filter(askable);
  const direct = directFor(g);
  async function getDirect(of: LinkVersion) {
    g.doing = true;
    redraw();
    try {
      g.direct = { ...await directOf(of), id: of.id };
      g.problem = undefined;
    } catch (e) {
      g.problem = errorOf(e);
    }
    g.doing = false;
    redraw();
  }
  function pick(x: LinkVersion) {
    g.chosen = x;
    g.problem = undefined;
    g.open = false;
    redraw();
    if (brief && mode === "directs") void getDirect(x);
  }
  async function check() {
    setAsking(true);
    try {
      const found = await links.check(unknown.map((x) => x.id));
      g.versions = g.versions.map((x) => (x.id in found ? { ...x, cached: found[x.id]! } : x));
    } catch (e) {
      g.problem = errorOf(e);
    }
    setAsking(false);
    redraw();
  }
  const missing = !g.searched ? null
    : v ? (brief && mode === "directs" && !direct && !busy && !g.doing ? t("links.batch.noDirect") : null)
      : checking ? t("links.batch.stage.checking")
        : !g.versions.length ? t("links.batch.noneOne")
          : !good.length ? t("links.batch.filtered")
            : good.some(askable) ? t("links.batch.unasked")
              : good.every((x) => !sendable(x, mode)) ? t("links.batch.onlyAddons")
                : good.some((x) => x.cached === null) ? t("links.batch.unsaid") : t("links.batch.notOnAllDebrid");
  const problem = g.doing ? null : g.problem ?? missing;
  const waiting = !g.searched || (checking && !v);
  const status = <span className={cx("text-xs", waiting ? "text-muted" : "text-red-600 dark:text-red-400")}>{!g.searched ? t("links.searching") : problem}</span>;
  const more = g.searched && others.length > 0 && (
    <button type="button" aria-expanded={!!g.open} className={cx("flex items-center gap-1 text-xs text-muted hover:text-ink", !brief && "w-full border-t border-line px-3.5 py-1")} title={t("links.batch.others", { count: others.length })} onClick={() => { g.open = !g.open; redraw(); }}>
      {g.open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}{brief ? `+${others.length}` : t("links.batch.others", { count: others.length })}
    </button>
  );
  const number = g.season !== null && <span className="w-11 shrink-0 font-mono text-xs font-semibold text-violet-700 dark:text-violet-300" title={g.name}>{code(g)}</span>;
  return (
    <li className={cx(!brief && "overflow-hidden rounded-xl border border-line bg-card")}>
      {!brief && (
        <div className="flex items-center gap-2.5 px-3.5 py-1.5">
          {number}
          <span className="min-w-0 flex-1 truncate text-[13px] font-medium" title={g.name}>{name ?? g.name}</span>
          {g.searched && !problem ? <span className="text-xs text-emerald-700 dark:text-emerald-400">{t("links.versions", { count: good.length })}</span> : status}
        </div>
      )}
      {v ? (
        <VersionLine key={v.id} v={v} series={series} busy={busy} chosen brief={brief} doing={g.doing} direct={direct} onDirect={() => getDirect(v)} before={brief && number} after={brief && <>{problem && status}{more}</>} />
      ) : brief && (
        <div className="flex items-center gap-2.5 px-3.5 py-1">{number}<span className="min-w-0 flex-1 truncate text-xs text-muted">{g.name}</span>{status}{more}</div>
      )}
      {!brief && more}
      {g.open && others.length > 0 && (
        <div className={cx(brief && "my-1 ml-14 border-l-2 border-line")}>
          {unknown.length > 0 && <div className="border-t border-line px-3.5 py-1"><Button variant="ghost" className={small} icon={<Zap size={13} />} loading={asking} disabled={busy || asking} title={t("links.checkHint")} onClick={check}>{t("links.check", { count: unknown.length })}</Button></div>}
          {listed.map((x) => <VersionLine key={x.id} v={x} series={series} busy={busy} brief={brief} onPick={() => pick(x)} />)}
          {others.length > listed.length && <p className="border-t border-line px-3.5 py-1 text-xs text-muted">{t("links.batch.hidden", { count: others.length - listed.length })}</p>}
        </div>
      )}
    </li>
  );
}

/** A version in one line: what it is, where it was found and what can be done with it. */
function VersionLine({ v, series, busy, chosen, brief, doing, direct, onDirect, onPick, before, after }: { doing?: boolean; v: LinkVersion; series: boolean; busy: boolean; chosen?: boolean; brief?: boolean; direct?: LinkDirect | null; onDirect?: () => Promise<void>; onPick?: () => void; before?: ReactNode; after?: ReactNode }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const [note, setNote] = useState<{ bad: boolean; text: string } | null>(null);
  const available = v.cached !== false;
  async function copy(what: () => Promise<string>) {
    try {
      const done = await copyText(await what());
      setNote({ bad: !done, text: t(done ? "links.copied" : "links.copyFailed") });
    } catch (e) {
      setNote({ bad: true, text: errorOf(e) });
    }
  }
  return (
    <div className={cx(!brief && "border-t border-line", chosen && !brief && "bg-violet-500/5")}>
      <div className={cx("flex flex-wrap items-center gap-x-2.5 gap-y-1 px-3.5", brief ? "py-1" : "py-1.5")}>
        {before}
        <div className="flex flex-wrap items-center gap-1">
          <VersionTags v={v} series={series} />
          {doing && <span role="status" className={cx(chip, tone.warn)}><Link2 size={11} />{t("links.batch.doing.direct")}</span>}
        </div>
        <span className="min-w-32 flex-1 truncate text-xs" title={[v.release, v.file !== v.release && v.file, v.details].filter(Boolean).join("\n")}>
          {v.release}{(v.file && v.file !== v.release || v.details && v.details !== v.release) && <span className="text-muted"> · {v.file && v.file !== v.release ? v.file : v.details}</span>}
        </span>
        <div className="flex flex-wrap items-center gap-1">
          {note && <span className={cx("text-xs", note.bad ? "text-red-600 dark:text-red-400" : "text-muted")}>{note.text}</span>}
          {after}
          {chosen && !brief && <span className="flex items-center gap-1 text-xs font-medium text-emerald-700 dark:text-emerald-400"><Check size={12} />{t("links.batch.picked")}</span>}
          {onPick && <Button variant="secondary" className={small} disabled={busy} onClick={onPick}>{t("links.batch.pick")}</Button>}
          {chosen && v.torrent && !brief && <Button variant="secondary" className={small} onClick={() => copy(async () => (await links.magnets([v.id]))[v.id]!)}>{t("links.magnets.copy")}</Button>}
          {brief && direct && <Button variant="secondary" className={cx(iconOnly, "text-emerald-700 dark:text-emerald-400")} icon={<Copy size={13} />} aria-label={t("links.direct.copyLink")} title={`${t("links.direct.copyLink")}: ${direct.name}`} onClick={() => copy(async () => direct.url)} />}
          {onDirect && !direct && available && (brief
            ? <Button variant="secondary" className={iconOnly} icon={<Link2 size={14} />} disabled={busy || !!doing} aria-label={t("links.direct.get")} title={t("links.direct.get")} onClick={onDirect} />
            : <Button variant="secondary" className={small} disabled={busy || !!doing} onClick={onDirect}>{t("links.direct.get")}</Button>)}
        </div>
      </div>
      {!brief && direct && <DirectLine direct={direct} />}
    </div>
  );
}
