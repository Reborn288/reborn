// What «Buscar enlaces» does on this side: asking Nebula for an address,
// remembering what was heard, and giving links to other programs.
import { links, type LinkDirect, type LinkHeard, type LinkVersion } from "./ipc";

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
// week, and nothing more for a while once it says no.
const ASK = "https://nebula.dns.army/api/v1/public/resolve/";
const KEY = "reborn.links.nebula";
const STOP_KEY = "reborn.links.nebulaStop";
const EVERY_MS = 2000;
const WEEK = 7 * DAY;

interface Answer { url: string; previous: string | null }
export interface NebulaStop { until: number; why: "links_nebula_banned" | "links_nebula_limit" }

export function nebulaStop(): NebulaStop | null {
  try {
    const stop = JSON.parse(localStorage.getItem(STOP_KEY) ?? "null") as NebulaStop | null;
    return stop && stop.until > Date.now() ? stop : null;
  } catch {
    return null;
  }
}
function halt(why: NebulaStop["why"], ms: number): never {
  localStorage.setItem(STOP_KEY, JSON.stringify({ until: Date.now() + ms, why } satisfies NebulaStop));
  throw why;
}

let turn: Promise<unknown> = Promise.resolve();
let last = 0;

async function ask(reference: string): Promise<Answer> {
  const known = read<Answer>(KEY)[reference];
  if (known && Date.now() - known.at < WEEK) return known;
  const mine = turn.then(async () => {
    const stop = nebulaStop();
    if (stop) throw stop.why;
    const wait = last + EVERY_MS - Date.now();
    if (wait > 0) await new Promise((r) => setTimeout(r, wait));
    last = Date.now();
    let reply: Response;
    try {
      reply = await fetch(ASK + encodeURIComponent(reference), { headers: { Accept: "application/json" } });
    } catch {
      throw "links_nebula_network";
    }
    const body = (await reply.json().catch(() => ({}))) as { url?: string; previous_url?: string; status?: string };
    if (reply.status === 403 && body.status?.toLowerCase() === "banned") halt("links_nebula_banned", 3600e3);
    if (reply.status === 403 || reply.status === 429) halt("links_nebula_limit", 600e3);
    if (reply.status === 404) throw "links_nebula_gone";
    if (!reply.ok || !body.url) throw "links_nebula_answer";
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

export async function directOf(v: LinkVersion): Promise<LinkDirect> {
  await prepare(v);
  return links.direct(v.id);
}

// ───────────── what was heard ─────────────
const HEARD = "reborn.links.heard";
const MONTH = 30 * DAY;
const heardKey = (v: LinkVersion) => [v.nebula ?? "", v.file ?? v.release, v.size ?? ""].join("|");
let heard: Record<string, { heard: LinkHeard; at: number }> | null = null;
const memory = () => (heard ??= read<{ heard: LinkHeard }>(HEARD));

export function heardBefore(v: LinkVersion): LinkHeard | undefined {
  const known = memory()[heardKey(v)];
  return known && Date.now() - known.at < MONTH ? known.heard : undefined;
}
const hearing = new Map<string, Promise<LinkHeard>>();
/** Listens to it, unless it was already heard. Asked for again meanwhile
 * (closed and opened, or in a batch), it is still listened to once. */
export function hear(v: LinkVersion, again = false): Promise<LinkHeard> {
  const known = heardBefore(v);
  if (known && !again) return Promise.resolve(known);
  const key = heardKey(v);
  const running = hearing.get(key);
  if (running) return running;
  const task = (async () => {
    await prepare(v);
    const result = await links.listen(v.id);
    memory()[key] = { heard: result, at: Date.now() };
    write(HEARD, memory(), MONTH, 400);
    return result;
  })().finally(() => hearing.delete(key));
  hearing.set(key, task);
  return task;
}

/** Its name does not say Spain's Spanish, or only its uploader does. */
export const doubtful = (v: LinkVersion) => !v.audio.includes("cast") || v.declared;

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
