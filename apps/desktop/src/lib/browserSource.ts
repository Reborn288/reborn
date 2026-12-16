// Web interface: this browser as the origin of «Subir». The server (e.g. a
// VPS) asks for byte ranges of files chosen on this computer over a
// WebSocket and uploads them as they arrive; it never stores them. The
// files stay in memory while this tab is open; after reopening it, the user
// chooses them again and the uploads go on (they are matched by fingerprint).
import { isWeb, webSession } from "./ipc";

export interface BrowserFileRef { name: string; size: number; fingerprint: string }

const SAMPLE = 1024 * 1024;
const files = new Map<string, File>();
let socket: WebSocket | null = null;
let retry = 0;
let timer: ReturnType<typeof setTimeout> | null = null;
const listeners = new Set<(connected: boolean) => void>();

/** 128-bit hash (four 32-bit lanes, murmur-style mixing) as 32 hex digits. */
function hash128(parts: Uint8Array[]): string {
  let h1 = 0x9e3779b1, h2 = 0x85ebca6b, h3 = 0xc2b2ae35, h4 = 0x27d4eb2f;
  for (const p of parts) {
    for (let i = 0; i < p.length; i++) {
      const k = p[i];
      h1 = Math.imul(h1 ^ k, 0x01000193);
      h2 = Math.imul(h2 ^ k, 0x5bd1e995);
      h3 = Math.imul(h3 ^ k, 0x1b873593);
      h4 = Math.imul(h4 ^ k, 0xcc9e2d51);
    }
    h1 = Math.imul(h1 ^ (h2 >>> 15), 0x85ebca6b) ^ h3;
    h2 = Math.imul(h2 ^ (h3 >>> 13), 0xc2b2ae35) ^ h4;
    h3 = Math.imul(h3 ^ (h4 >>> 16), 0x27d4eb2f) ^ h1;
    h4 = Math.imul(h4 ^ (h1 >>> 17), 0x165667b1) ^ h2;
  }
  return [h1, h2, h3, h4].map((h) => (h >>> 0).toString(16).padStart(8, "0")).join("");
}

/** Fingerprint of a file: its size and samples of its start, middle and end. */
export async function fingerprint(file: File): Promise<string> {
  const at = [0, Math.max(0, Math.floor(file.size / 2) - SAMPLE / 2), Math.max(0, file.size - SAMPLE)];
  const parts = [new TextEncoder().encode(String(file.size))];
  for (const start of at) parts.push(new Uint8Array(await file.slice(start, start + SAMPLE).arrayBuffer()));
  return hash128(parts);
}

/** Keeps `chosen` available to the server; returns their references. */
export async function holdFiles(chosen: File[]): Promise<BrowserFileRef[]> {
  const refs: BrowserFileRef[] = [];
  for (const f of chosen) {
    const fp = await fingerprint(f);
    files.set(fp, f);
    refs.push({ name: f.name, size: f.size, fingerprint: fp });
  }
  announce();
  connect();
  return refs;
}

/** Fingerprints of the files this tab holds. */
export function heldFingerprints(): string[] {
  return [...files.keys()];
}

export function onConnection(f: (connected: boolean) => void): () => void {
  listeners.add(f);
  f(socket?.readyState === WebSocket.OPEN);
  return () => listeners.delete(f);
}

function announce() {
  if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ type: "files", fingerprints: heldFingerprints() }));
}

async function answer(req: { id: number; fingerprint: string; start: number; end: number }) {
  const file = files.get(req.fingerprint);
  const fail = (error: string) => socket?.send(JSON.stringify({ type: "error", id: req.id, error }));
  if (!file) return fail("file_missing");
  if (req.end > file.size || req.start > req.end) return fail("file_changed");
  try {
    const data = new Uint8Array(await file.slice(req.start, req.end).arrayBuffer());
    if (data.length !== req.end - req.start) return fail("file_changed");
    const out = new Uint8Array(8 + data.length);
    new DataView(out.buffer).setBigUint64(0, BigInt(req.id));
    out.set(data, 8);
    socket?.send(out);
  } catch {
    fail("file_changed");
  }
}

/** Opens (or keeps open) the connection the server reads through. */
export async function connect() {
  if (!isWeb() || socket || timer) return;
  const session = await webSession();
  const proto = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(`${proto}://${location.host}/api/ws/browser-source?csrf=${encodeURIComponent(session.csrf ?? "")}`);
  ws.binaryType = "arraybuffer";
  socket = ws;
  ws.onopen = () => {
    retry = 0;
    announce();
    listeners.forEach((f) => f(true));
  };
  ws.onmessage = (e) => {
    if (typeof e.data !== "string") return;
    const msg = JSON.parse(e.data);
    if (msg.type === "read") void answer(msg);
  };
  ws.onclose = () => {
    socket = null;
    listeners.forEach((f) => f(false));
    // back with backoff while files are held (the server may have restarted)
    if (files.size) {
      const wait = Math.min(30_000, 1000 * 2 ** retry++);
      timer = setTimeout(() => { timer = null; void connect(); }, wait);
    }
  };
}
