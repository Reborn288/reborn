// What «Buscar enlaces» looks for and chooses, without anything on screen:
// which episodes, the best version of each, and which requests are fulfilled.
import type { LinkDirect, LinkEpisode, LinkKind, LinkSheet, LinkVersion, RequestItem } from "./ipc";

/** A title to look for: what was asked for, or a part of a series. */
export interface BatchTitle {
  key: string;
  kind: LinkKind;
  tmdbId: number | null;
  name: string;
  year: string;
  poster: string | null;
  /** From «Peticiones»: only what is still asked for is looked for. */
  requests?: RequestItem[];
  /** Of those requests, only what was ticked. */
  only?: { ids: number[]; episodes: [number, number][] };
  /** From a title already open. */
  sheet?: LinkSheet;
  season?: number;
  episode?: number;
}

export interface Goal {
  season: number | null;
  episode: number | null;
  tmdb: [number, number][];
  name: string;
  versions: LinkVersion[];
  /** The one to send. */
  chosen: LinkVersion | null;
  searched: boolean;
  /** One of its versions is in «Subir». */
  sent?: boolean;
  /** The address of version `id`. */
  direct?: LinkDirect & { id: number };
  problem?: string;
  /** The address of the chosen version is being obtained. */
  doing?: boolean;
  /** Its other versions are shown. */
  open?: boolean;
}

/** What is sent: what gives a magnet (or is on Nebula), or anything whose address was obtained. */
export type Mode = "magnets" | "directs";
export interface SearchFilter { quality: number; maxGb: string; spanish: boolean }

const GB = 1024 ** 3;

export const asked = (r: RequestItem) => r.status === "pending" || r.status === "in_progress";
/** What the requests and Reborn's catalog call an episode. */
export const pairsOf = (sheet: LinkSheet, season: number, e: LinkEpisode): [number, number][] => (e.tmdb.length || sheet.renumbered ? e.tmdb : [[season, e.episode]]);
const matches = (r: RequestItem, [s, e]: [number, number]) => (r.season === null ? s > 0 : r.season === s && (r.episode === null || r.episode === e));
/** Whether an episode was asked for. */
export const isAsked = (open: RequestItem[], pairs: [number, number][]) => pairs.some((p) => open.some((r) => matches(r, p)));

/** The film, or the episodes to look for. */
export function goalsOf(title: BatchTitle, sheet: LinkSheet, skipHave: boolean): Goal[] {
  const goal = (season: number | null, episode: number | null, name: string, tmdb: [number, number][] = []): Goal => ({ season, episode, name, tmdb, versions: [], chosen: null, searched: false });
  if (title.kind === "movie") return [goal(null, null, sheet.name)];
  const today = new Date().toISOString().slice(0, 10);
  const { only } = title;
  const open = title.requests?.filter((r) => asked(r) && (!only || only.ids.includes(r.id)));
  const ticked = (p: [number, number]) => only?.episodes.some(([s, e]) => s === p[0] && e === p[1]) ?? false;
  const out: Goal[] = [];
  const seen: [number, number][] = [];
  for (const { season, episodes } of sheet.seasons) {
    if (title.season !== undefined ? season !== title.season : season === 0 && !open) continue;
    for (const e of episodes) {
      const pairs = pairsOf(sheet, season, e);
      seen.push(...pairs);
      if (title.episode !== undefined) {
        if (e.episode === title.episode) out.push(goal(season, e.episode, e.name, pairs));
        continue;
      }
      if (open && !isAsked(open, pairs) && !pairs.some(ticked)) continue;
      // one asked for by its number is wanted whatever the catalog says
      const byNumber = open && pairs.some((p) => ticked(p) || open.some((r) => r.episode !== null && matches(r, p)));
      if (e.date && e.date > today || e.in_reborn && !byNumber && (open || skipHave)) continue;
      out.push(goal(season, e.episode, e.name, pairs));
    }
  }
  // asked for by a number the title does not have: say so instead of leaving it out
  const numbers = [...(open ?? []).flatMap((r): [number, number][] => (r.season !== null && r.episode !== null ? [[r.season, r.episode]] : [])), ...(only?.episodes ?? [])];
  for (const [s, e] of numbers) {
    if ((title.season === undefined || title.season === s) && !seen.some((p) => p[0] === s && p[1] === e)) out.push({ ...goal(s, e, ""), searched: true, problem: "links_episode_unknown" });
  }
  return out;
}

/** Whether a version passes the filters. */
export function accepts(v: LinkVersion, { quality, maxGb, spanish }: SearchFilter): boolean {
  const limit = Number(maxGb.replace(",", ".")) || 0;
  return v.resolution >= quality
    && (!limit || v.size === null || v.size <= limit * GB)
    && (!spanish || v.audio.includes("cast") || v.audio.includes("esp"));
}

export const sendable = (v: LinkVersion, mode: Mode) => mode === "directs" || v.torrent || v.nebula !== null;
/** Whether AllDebrid can still say if it has it. */
export const askable = (v: LinkVersion) => v.torrent && v.cached === null;

/** The best version known to be ready. One nobody can tell about is never
 * chosen alone: it may be a notice in place of the video. */
export function choose(goal: Goal, filter: SearchFilter, mode: Mode) {
  goal.chosen = goal.versions.find((v) => v.cached === true && sendable(v, mode) && accepts(v, filter)) ?? null;
}

/** The versions better than the best one known to be ready, not asked about yet. */
export function better(goal: Goal, filter: SearchFilter, mode: Mode) {
  const good = goal.versions.filter((v) => sendable(v, mode) && accepts(v, filter));
  const ready = good.findIndex((v) => v.cached === true);
  return (ready < 0 ? good : good.slice(0, ready)).filter(askable);
}

/** The requests that what is already in «Subir» fulfils: an episode when it is
 * there, and a whole season or series only when nothing of it is missing. */
export function fulfilled(title: BatchTitle, goals: Goal[], pending: RequestItem[]): { ids: number[]; episodes: [number, number][]; left: number } {
  const done = goals.filter((g) => g.sent);
  const ids = pending.filter((r) => {
    if (title.kind === "movie") return done.length > 0;
    // wider than what was looked for
    if (r.season === null && title.season !== undefined) return false;
    if (r.episode === null && title.episode !== undefined) return false;
    const its = goals.filter((g) => g.tmdb.some((p) => matches(r, p)));
    // an episode split in two on TMDB may have come from another one
    return its.length > 0 && (r.episode === null ? its.every((g) => g.sent) : its.some((g) => g.sent));
  }).map((r) => r.id);
  const episodes = (title.only?.episodes ?? []).filter(([s, e]) => done.some((g) => g.tmdb.some((p) => p[0] === s && p[1] === e)));
  return { ids, episodes, left: pending.length - ids.length + (title.only?.episodes.length ?? 0) - episodes.length };
}
