// What «Buscar enlaces» does on this side: asking Nebula for an address, and
// giving links to other programs.
import { links, type LinkDirect, type LinkVersion } from "./ipc";

function read<T>(key: string): Record<string, T & { at: number }> {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, T & { at: number }>;
  } catch {
    return {};
  }
}
/** Saves it with the entries still fresh, the newest `max`. */
function write<T>(key: string, all: Record<string, T & { at: number }>, keepMs: number, max: number) {
  const fresh = Object.entries(all).filter(([, v]) => Date.now() - v.at < keepMs).sort((a, b) => b[1].at - a[1].at).slice(0, max);
  try {
    localStorage.setItem(key, JSON.stringify(Object.fromEntries(fresh)));
  } catch { /* private window: only for now */ }
}
const DAY = 864e5;

// ───────────── Nebula ─────────────
// Nebula only answers to homes: the address is asked for from here, not from
// the computer Reborn runs on. One every two seconds, each remembered for a
// week. It may be down or go away: no question waits long, and nothing more is
// asked for a while once it says no or does not answer twice in a row.
const ASK = "https://nebula.dns.army/api/v1/public/resolve/";
const KEY = "reborn.links.nebula";
const STOP_KEY = "reborn.links.nebulaStop";
const EVERY_MS = 2000;
const WAIT_MS = 10_000;
const SILENT_MS = 600e3;
const WEEK = 7 * DAY;

interface Answer { url: string; previous: string | null }
export interface NebulaStop { until: number; why: "links_nebula_banned" | "links_nebula_limit" | "links_nebula_network" }

export function nebulaStop(): NebulaStop | null {
  try {
    const stop = JSON.parse(localStorage.getItem(STOP_KEY) ?? "null") as NebulaStop | null;
    return stop && stop.until > Date.now() ? stop : null;
  } catch {
    return null;
  }
}
function halt(why: NebulaStop["why"], ms: number): never {
  try {
    localStorage.setItem(STOP_KEY, JSON.stringify({ until: Date.now() + ms, why } satisfies NebulaStop));
  } catch { /* private window: it is asked again */ }
  throw why;
}

let turn: Promise<unknown> = Promise.resolve();
let last = 0;
/** Questions without an answer, in a row. */
let silent = 0;

/** Its answer, whole, or nothing when it takes too long. */
async function reach(reference: string): Promise<{ status: number; ok: boolean; body: { url?: string; previous_url?: string; status?: string } } | null> {
  const gone = new AbortController();
  const timer = setTimeout(() => gone.abort(), WAIT_MS);
  try {
    const reply = await fetch(ASK + encodeURIComponent(reference), { headers: { Accept: "application/json" }, signal: gone.signal });
    const body: unknown = await reply.json().catch(() => null);
    if (gone.signal.aborted) return null;
    return { status: reply.status, ok: reply.ok, body: body && typeof body === "object" ? body : {} };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

async function ask(reference: string): Promise<Answer> {
  const known = read<Answer>(KEY)[reference];
  if (known && Date.now() - known.at < WEEK) return known;
  const mine = turn.then(async () => {
    const stop = nebulaStop();
    if (stop) throw stop.why;
    const wait = last + EVERY_MS - Date.now();
    if (wait > 0) await new Promise((r) => setTimeout(r, wait));
    last = Date.now();
    const reply = await reach(reference);
    if (!reply || reply.status >= 500) {
      if (++silent >= 2) {
        silent = 0;
        halt("links_nebula_network", SILENT_MS);
      }
      throw "links_nebula_network";
    }
    silent = 0;
    const { body } = reply;
    if (reply.status === 403 && String(body.status).toLowerCase() === "banned") halt("links_nebula_banned", 3600e3);
    if (reply.status === 403 || reply.status === 429) halt("links_nebula_limit", SILENT_MS);
    if (reply.status === 404) throw "links_nebula_gone";
    if (!reply.ok || typeof body.url !== "string" || !body.url) throw "links_nebula_answer";
    const answer = { url: body.url, previous: body.previous_url || null };
    write(KEY, { ...read<Answer>(KEY), [reference]: { ...answer, at: Date.now() } }, WEEK, 2000);
    return answer;
  });
  turn = mine.catch(() => {});
  return mine;
}

/** Leaves a version ready to be used: those of Nebula need their address. */
export async function prepare(v: LinkVersion) {
  if (!v.nebula) return;
  const { url, previous } = await ask(v.nebula);
  await links.nebulaResolved(v.nebula, url, previous);
}

/** An address that did not work is asked for again the next time: Nebula moves its files. */
export function forget(v: LinkVersion) {
  if (!v.nebula) return;
  const all = read<Answer>(KEY);
  delete all[v.nebula];
  write(KEY, all, WEEK, 2000);
}

export async function directOf(v: LinkVersion): Promise<LinkDirect> {
  await prepare(v);
  try {
    return await links.direct(v.id);
  } catch (e) {
    forget(v);
    throw e;
  }
}

/** Too small for the picture it announces: squeezed, cut, or a notice. */
export function tiny(v: LinkVersion, series: boolean) {
  const GB = 1024 ** 3;
  const least = v.resolution >= 2160 ? [1, 4] : v.resolution >= 1080 ? [0.15, 1] : v.resolution >= 720 ? [0.1, 0.5] : [0.05, 0.3];
  return v.size !== null && v.size < least[series ? 0 : 1]! * GB;
}

// ───────────── for other programs ─────────────
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // the web interface opened by its address, without HTTPS
    const area = document.createElement("textarea");
    area.value = text;
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.append(area);
    area.select();
    const done = document.execCommand("copy");
    area.remove();
    return done;
  }
}

export function saveText(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name.replace(/[\\/:*?"<>|]+/g, " ").trim();
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export const playlist = (items: { name: string; url: string }[]) =>
  `#EXTM3U\n${items.map((i) => `#EXTINF:-1,${i.name.replace(/[\r\n]+/g, " ")}\n${i.url}`).join("\n")}\n`;
