// Development-only IPC mock (VITE_MOCK=1) to preview and test the UI in a
// normal browser. Never included in production builds.
//
// URL flags: `?setup` starts in the setup; `?state=paused|problem|waiting|
// resting|stopped|outside|quota|cap` forces a dashboard state; `?fail=destination`
// makes the destination check fail with a login error; `?rank=low|new|N` puts you
// below the top 50 of the ranking, out of it or in place N; `?uploading=N`
// leaves N people uploading. `?catalog=unsupported|offline|indexing`
// changes the «Catálogo» tab; `?turbo=win10|cancel|fail` the Turbo card.
// `?left=SECONDS` sets what the upload in progress still needs.
// `?stop=countdown|waiting|missed|failed|permission` shows a stop under way or its problem.
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { roleDownloads, roleUploads, type AfterAction, type AfterNotice, type AfterPlan, type CatalogBrowseRequest, type CatalogBrowseVersion, type CatalogFacetValue, type CatalogIdentity, type CatalogTitle, type CatalogVersion, type DirectDownloadProgress, type PublicationReview, type RenameItem, type ScheduledStop, type StremioSavedAddon, type WorkerConfig } from "./ipc";

export function installMocks() {
  mockWindows("main");
  const q = new URLSearchParams(location.search);
  const forced = q.get("state");
  let joined = !q.has("setup");
  let coordUrl = "https://coord.example";
  let sourceOk = joined && !q.has("direct");
  let destOk = joined;
  let paused = forced === "paused";
  // `?left=SECONDS`: what the upload in progress still needs.
  const pace = q.has("left") ? 2.8e9 / Number(q.get("left")) : 76e6;
  // `?nopremium` (all the work stops) or `?nopremium=nzb`; paid at the second check.
  let noPremium = q.has("nopremium");
  let premiumChecks = 0;
  let afterCurrent: AfterAction | null = null;
  let uploadAfter: AfterPlan | null = null;
  let scheduledStop: ScheduledStop | null = null;
  // `?stop=countdown|waiting|missed|failed|permission`: a stop under way or its problem.
  const stop = q.get("stop");
  let stopping: AfterAction | null = stop === "waiting" ? "poweroff" : null;
  let notice: AfterNotice | null = stop === "missed" ? { kind: "missed", at: Math.floor(Date.now() / 1000) - 5 * 3600, action: "poweroff" }
    : stop === "failed" ? { kind: "poweroff_failed", error: "systemctl: Interactive authentication required." }
    : stop === "permission" ? { kind: "no_permission", error: "osascript: Not authorized to send Apple events to System Events. (-1743)" } : null;
  let poweroffAt: number | null = stop === "countdown" ? Math.floor(Date.now() / 1000) + 28 : null;
  let running = forced !== "stopped" && forced !== "problem";
  let up = 0;
  let turbo = false;
  const upBy: Record<string, number> = {};
  let down = 0;
  let sinceReset = forced === "cap" ? 500e9 : 120e9;
  const nicks = ["marta_ul", "kiko88", null, "n0va", "lince", "pixel", "otto", null, "rayo", "bea_up"];
  // `?rank=low` (63rd), `new` (not ranked yet) or your place in the ranking.
  const place = q.get("rank") === "low" ? 63 : q.get("rank") === "new" ? 0 : Number(q.get("rank")) || 2;
  const ranking = Array.from({ length: 50 }, (_, i) => ({
    position: i + 1, nick: i === place - 1 ? "zeta" : (nicks[i % nicks.length] && `${nicks[i % nicks.length]}${i >= 10 ? i : ""}`),
    you: i === place - 1, bytes_uploaded: Math.round(42e12 / (i + 1)), jobs_completed: Math.max(1, 270 - i * 5),
  }));
  if (place > 50) ranking.push({ position: place, nick: "zeta", you: true, bytes_uploaded: 0.4e12, jobs_completed: 4 });
  const inHours = (h: number) => new Date(Date.now() + h * 3600e3).toISOString();
  const availability = () =>
    forced === "resting" ? { state: "resting", until: inHours(0.5) }
      : forced === "outside" ? { state: "outside_schedule", next_start: inHours(5) }
      : forced === "quota" ? { state: "quota_reached", resets_at: inHours(7) }
      : forced === "cap" && sinceReset > 0 ? { state: "upload_cap_reached", limit: 500e9 }
      : { state: "available" };
  const cfg: WorkerConfig = {
    version: 1, language: "es",
    usenet_profiles: joined
      ? [{ name: "destino", host: "news.vipernews.com", port: 563, tls: true, username: "demo", max_connections: 40, newsgroups: ["alt.binaries.flowed"], segment_size: 716800, ca_pem: null, role: "upload" },
         { name: "subida2", host: "news.newshosting.com", port: 563, tls: true, username: "demo3", max_connections: 30, newsgroups: ["alt.binaries.flowed"], segment_size: 716800, ca_pem: null, role: "both" },
         { name: "origen", host: "news.usenetexpress.com", port: 563, tls: true, username: "demo4", max_connections: 20, newsgroups: [], segment_size: 716800, ca_pem: null, role: "download" },
         { name: "comprobador", host: "news.eweka.nl", port: 563, tls: true, username: "demo2", max_connections: 20, newsgroups: [], segment_size: 716800, ca_pem: null, role: "checker" }]
      : [],
    active_usenet_profile: joined ? "destino" : null,
    limits: { download: 0, upload: 0, buffer_budget: 67108864, max_concurrent_jobs: 1, download_connections: 3 },
    schedule: forced === "cap" ? { stop_after_upload: 500e9 } : {}, coordinator: { enabled: joined, url: joined ? "https://coord.example" : null, worker_id: joined ? "w1" : null, consent_at: null },
    output_dir: null, nick: "zeta", source: joined ? "alldebrid" : null, source_usenet_profile: null,
  };
  // «Renombrador multimedia»: a small in-memory session with sample items;
  // the «Subir» tab has its own list (`scope: "upload"`).
  const mr = renamerMock();
  const mrUpload = renamerMock(true);
  const uploadsMock = uploadMock(mrUpload, () => joined, q.get("upload"));
  const t0 = Date.now();
  // Nebula is asked by the page itself: `?nebula=banned` for its refusal
  const realFetch = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    if (!String(input).startsWith("https://nebula.dns.army/")) return realFetch(input, init);
    return q.get("nebula") === "banned"
      ? new Response(JSON.stringify({ status: "banned" }), { status: 403 })
      : new Response(JSON.stringify({ url: "https://1fichier.com/?mock123", previous_url: null }), { status: 200 });
  };
  mockIPC((cmd, args) => {
    if (cmd.startsWith("mr_") || cmd === "plugin:dialog|open") {
      const a = (args ?? {}) as Record<string, unknown>;
      return (a.scope === "upload" ? mrUpload : mr)(cmd, a);
    }
    if (cmd.startsWith("up_") || cmd.startsWith("lk_") || cmd === "browser_status") return uploadsMock(cmd, (args ?? {}) as Record<string, unknown>);
    if (cmd === "fs_browse") return fsMock((args ?? {}) as Record<string, unknown>);
    if (cmd.startsWith("tg_")) return telegramMock(cmd, (args ?? {}) as Record<string, unknown>);
    if (cmd.startsWith("catalog_")) return catalogMock(cmd, (args ?? {}) as Record<string, unknown>, () => joined, q.get("catalog"));
    if (cmd.startsWith("rq_")) return requestsMock(cmd, (args ?? {}) as Record<string, unknown>, () => joined, q.get("requests"));
    const el = (Date.now() - t0) / 1000;
    const now = Math.floor(Date.now() / 1000);
    switch (cmd) {
      case "overview": {
        const { usenet_profiles: profiles, checker } = cfg;
        const enabled = profiles.filter((p) => p.enabled !== false);
        const destination = destOk && enabled.some((p) => roleUploads(p.role) || (!p.role && p.name === cfg.active_usenet_profile));
        const checkerProfile = enabled.find((p) => checker
          ? p.name === checker.profile && (roleDownloads(p.role) || p.role === "checker")
          : p.role === "checker");
        const active = running && destination && !paused && (!forced || (forced === "cap" && sinceReset === 0));
        // per-account split of what is posted (by connections, with drift)
        const posters = enabled.filter((p) => roleUploads(p.role));
        const conns = (p: (typeof profiles)[number]) => p.max_connections;
        const postingConnections = posters.reduce((total, account) => total + conns(account), 0);
        // ?resumed shows a job that reads again what it had already uploaded
        const resumed = new URLSearchParams(location.search).has("resumed") && el * 76e6 < 2.1e9;
        if (active) {
          const step = 38e6 * 2 + Math.sin(el) * 3e6;
          const weights = posters.map((p, i) => conns(p) * (1 + 0.25 * Math.sin(el / 3 + i * 2)));
          const sum = weights.reduce((a, b) => a + b, 0) || 1;
          posters.forEach((p, i) => { upBy[p.name] = (upBy[p.name] ?? 0) + (resumed ? 0 : (step * weights[i]) / sum); });
          up += resumed ? 0 : step;
          down += 40e6 * 2;
        }
        const total = 4.7e9;
        return {
          account_suspended: q.has("suspended"),
          account_not_premium: noPremium, nzb_jobs: q.get("nopremium") === "nzb",
          alldebrid_configured: sourceOk, proxy_passwords_configured: { alldebrid: false, direct: false }, source: cfg.source, source_configured: sourceOk, destination_configured: destination, coordinator_joined: joined,
          upload_from_link: sourceOk, upload_from_nzb: destination,
          keyring_available: true, coordinator_url: joined ? coordUrl : null, default_coordinator_url: "https://coord.example",
          worker_running: running && destination, worker_error: forced === "problem" ? "worker: usenet: authentication failed (481): Authentication failed" : null,
          worker_job: active ? { total_bytes: total, total_segments: 6556, bytes_downloaded: 0, bytes_uploaded: 0, bytes_confirmed: Math.min(total, 1.9e9 + el * pace), segments_confirmed: 0, segments_skipped: 0, post_retries: 0, connections_open: resumed ? 0 : postingConnections, ...(resumed ? { recheck_total_bytes: 2.1e9, rechecked_bytes: Math.min(2.1e9, el * 76e6) } : {}) } : null,
          current_file: active ? "Sintel.2010.2160p.mkv" : null,
          availability: availability(),
          uploaded_24h: 84.2e9 + up,
          usage: { downloaded_today: 31.2e9, uploaded_today: 32.9e9 + up, active_secs_today: 3600, break_until: null, manual_pause: paused, uploaded_since_reset: sinceReset + up },
          language: cfg.language, setup_complete: joined && sourceOk && destination,
          bytes_down_total: down, bytes_up_total: up,
          connections_open: active && !resumed ? postingConnections : 0, connections_max: postingConnections,
          app_version: "0.1.54", update_available: null, update_required_version: null,
          checker_profile: checkerProfile?.name ?? null,
          can_poweroff: !q.has("web"),
          after_current: afterCurrent,
          upload_after: uploadAfter,
          scheduled_stop: scheduledStop,
          stopping,
          poweroff_at: poweroffAt,
          after_notice: notice,
          usenet_accounts: profiles.map((p) => ({
            name: p.name, host: p.host, role: p.role ?? null, enabled: p.enabled !== false, connections: conns(p), ready: true,
            bytes_up_total: Math.round(upBy[p.name] ?? 0),
          })),
          status: {
            last_error: null, coordinator_last_contact: now - 20, coordinator_unreachable_since: null, lease_expires_at: now + 240,
            network: null, network_at: null, premium: true, premium_until: now + 40 * 86400, premium_checked_at: now,
          },
        };
      }
      case "turbo_status": return { available: q.get("turbo") !== "win10", enabled: turbo };
      case "turbo_set":
        if (q.get("turbo") === "cancel") throw "turbo_cancelled";
        if (q.get("turbo") === "fail") throw "turbo_failed";
        turbo = (args as { enabled: boolean }).enabled;
        return { available: true, enabled: turbo };
      case "network_community":
        return joined
          ? {
              enabled: true, generated_at: now, upload_bytes_per_sec: 663e6 + Math.round(Math.sin(el / 5) * 4e6),
              total_bytes_uploaded: 151.5e12, total_jobs_completed: 1284, catalog: { done: 1284, active: 10, pending: 402 }, online_count: 14,
              // `?uploading=N`: how many are uploading; the rest are only
              // connected, or have a job but send nothing.
              online: ["marta_ul", "kiko88", "lince", "pixel", "otto", "rayo", "bea_up", "n0va", null, "zeta", "tomi", "sara", "luna", "gus"].map((nick, i) => ({
                nick, you: nick === "zeta", status: "available",
                upload_bytes_per_sec: i >= Number(q.get("uploading") ?? 10) ? 0 : nick === "zeta" ? 6e6 : (117 - i * 11) * 1e6,
                uploads: i === 7 || i > 11 ? [] : [{ title: ["Dune (2021) 2160p", "Dark T1 E3", "Arrival 1080p", "Cosmos T1 E7", "Heat (1995)", "Alien (1979)", "Tears of Steel 2160p", "", "Big Buck Bunny", "Sintel 2160p", "Spring 1080p", "Charge 1080p"][i], bytes_total: 4e9, bytes_confirmed: 4e9 * [0.24, 0.31, 1, 0.22, 0.07, 0.63, 0.5, 0, 0.88, 0.91, 0, 0][i] }],
              })),
              ranking,
              recent: [],
            }
          : null;
      case "get_config": return structuredClone(cfg);
      case "save_config": Object.assign(cfg, (args as { config: object }).config); return null;
      case "set_secret": return null;
      case "check_network_proxy": {
        const provider = ((args as { provider?: string })?.provider ?? "alldebrid") as "alldebrid" | "direct";
        const net = cfg.network;
        const p = provider === "direct" ? net?.direct : net?.alldebrid;
        const via = Boolean(net?.enabled && p?.enabled && p?.url);
        return via
          ? { provider, via_proxy: true, proxy_url: p?.url ?? null, public_ip: "185.213.154.68", mullvad_exit_ip: true, country: "Spain", city: "Madrid", latency_ms: 38 }
          : { provider, via_proxy: false, proxy_url: null, public_ip: "203.0.113.42", mullvad_exit_ip: false, country: "Spain", city: "Madrid", latency_ms: 19 };
      }
      case "check_alldebrid": sourceOk = true; if (noPremium && ++premiumChecks > 1) noPremium = false; return { username: "demo", premium: !noPremium, premium_until: now + 86400 * 40 };
      case "check_usenet": {
        const role = (args as { role?: string }).role;
        if (role === "destination" && q.get("fail") === "destination") throw "usenet: authentication failed (481): Authentication failed";
        if (role === "source") sourceOk = true;
        else destOk = true;
        return { connected: true, authenticated: true, posting_allowed: true };
      }
      case "set_manual_pause": paused = (args as { paused: boolean }).paused; afterCurrent = null; stopping = null; poweroffAt = null; return null;
      case "set_after_current": afterCurrent = (args as { action: AfterAction | null }).action ?? null; return null;
      case "set_upload_after": uploadAfter = (args as { plan: AfterPlan | null }).plan ?? null; return null;
      case "set_scheduled_stop": scheduledStop = (args as { stop: ScheduledStop | null }).stop ?? null; return null;
      case "cancel_poweroff": poweroffAt = null; stopping = null; return null;
      case "dismiss_after_notice": notice = null; return null;
      case "poweroff_now": poweroffAt = null; paused = true; return null;
      case "reset_upload_cap": sinceReset = 0; up = 0; return null;
      case "coordinator_join": joined = true; running = true; return "w1";
      case "coordinator_set_url": {
        const url = (args as { url: string }).url;
        if (url.includes("otro")) throw "coordinator: unauthorized (401)";
        coordUrl = url;
        return null;
      }
      case "coordinator_leave": joined = false; running = false; return null;
      case "worker_start": running = true; return null;
      case "worker_stop": running = false; return null;
      default: return null;
    }
  }, { shouldMockEvents: true });
}

function renamerMock(upload = false) {
  type Item = Record<string, unknown> & { id: number; status: string; proposed: string | null; original: string };
  const det = (v: string, a: string) => ({ source: "native", video_format: v, resolution: v === "2160p" ? "3840x2160" : "1920x1080", video_codec: "h265", hdr: v === "2160p" ? "HDR10" : "", audio: [{ codec: a, channels: "6ch", language: "spa" }], size: 4.2e9 });
  const cand = (id: string, title: string, year: number, score: number, kind = "movie") => ({ provider: kind === "tv" ? "tvdb" : "tmdb", kind, id, title, original_title: title, year, overview: "", has_poster: true, score, tmdb_id: kind === "tv" ? "" : id, tvdb_id: kind === "tv" ? id : "", release_date: `${year}-01-01` });
  const sample = (): Item[] => [
    { id: 1, kind: "movie", folder: "/Users/demo/Descargas", original: "Dune.Part.Two.2024.2160p.UHD.mkv", proposed: "Dune Parte dos (2024)/Dune Parte dos (2024) 2160p HDR10 EAC3.mkv", moves: [{ from: "/a/1", to: "/b/1", from_name: "Dune.Part.Two.2024.2160p.UHD.mkv", to_name: "Dune Parte dos (2024)/Dune Parte dos (2024) 2160p HDR10 EAC3.mkv" }], title: "Dune Part Two", year: 2024, season: -1, episodes: [], details: det("2160p", "EAC3"), candidates: [cand("693134", "Dune: Parte dos", 2024, 1)], chosen: cand("693134", "Dune: Parte dos", 2024, 1), auto_chosen: true, status: "ready", problem: null },
    { id: 2, kind: "movie", folder: "/Users/demo/Descargas", original: "Alien.mkv", proposed: null, moves: [], title: "Alien", year: 0, season: -1, episodes: [], details: det("1080p", "DTS"), candidates: [cand("348", "Alien, el octavo pasajero", 1979, 0.89), cand("8077", "Alien³", 1992, 0.85)], chosen: null, auto_chosen: false, status: "needs_choice", problem: null },
    { id: 3, kind: "tv", folder: "/Users/demo/Series/The Bear", original: "The.Bear.S02E03.1080p.mkv", proposed: "The Bear - S02E03 - Sundae.mkv", moves: [{ from: "/a/3", to: "/b/3", from_name: "The.Bear.S02E03.1080p.mkv", to_name: "The Bear - S02E03 - Sundae.mkv" }], title: "The Bear", year: 0, season: 2, episodes: [3], details: det("1080p", "EAC3"), candidates: [cand("412", "The Bear", 2022, 1, "tv")], chosen: cand("412", "The Bear", 2022, 1, "tv"), auto_chosen: true, status: "ready", problem: null },
    { id: 4, kind: "movie", folder: "/Users/demo/Descargas", original: "Alien.1979.mkv", proposed: "Alien, el octavo pasajero (1979)/Alien, el octavo pasajero (1979) 1080p DTS.mkv", moves: [], title: "Alien", year: 1979, season: -1, episodes: [], details: det("1080p", "DTS"), candidates: [], chosen: cand("348", "Alien, el octavo pasajero", 1979, 1), auto_chosen: true, status: "conflict", problem: "exists" },
  ];
  let items: Item[] = [];
  const options = { tv_organize: false, tv_root: null as string | null };
  const keys = { tmdb: true, tvdb: false, tvdb_pin: false };
  let undo: Item[] = [];
  const history: Record<string, unknown>[] = [
    {
      timestamp: Math.floor(Date.now() / 1000) - 3600,
      action: "rename",
      kind: "movie",
      from: "/Users/demo/Descargas/Interstellar.2014.2160p.mkv",
      to: "/Users/demo/Descargas/Interstellar (2014) 2160p HDR10 DTS.mkv",
      tmdb_id: "157336",
      tvdb_id: null,
      match_source: "filename",
      warnings: [],
    },
  ];
  const audioLanguages = (item: Item) => (item.audio_languages as string[] | undefined)
    ?? (item.details as ReturnType<typeof det>).audio.map(({ language }) => language).filter(Boolean);
  const state = () => structuredClone({ items: items.map((item) => {
    const chosen = item.chosen as RenameItem["chosen"];
    const catalog_identity = chosen && {
      kind: item.kind,
      tmdb_id: Number(chosen.tmdb_id) || null,
      tvdb_id: Number(chosen.tvdb_id) || null,
      season: item.kind === "tv" ? item.season : null,
      episodes: item.episodes,
    };
    return { ...item, audio_languages: audioLanguages(item), catalog_identity: catalog_identity || undefined };
  }), options, can_undo: undo.length > 0, keys, mediainfo_library: null, mediainfo_version: null });
  return (cmd: string, a: Record<string, unknown>) => {
    switch (cmd) {
      // `localStorage["mock.dialog"]` (a JSON list) picks other paths
      case "plugin:dialog|open": return JSON.parse(localStorage.getItem("mock.dialog") ?? '["/Users/demo/Descargas"]');
      case "mr_scan": {
        const before = items.length;
        const found_video = !(a.paths as string[]).every((path) => /mock-(empty|unreadable)/.test(path));
        if (found_video && !items.length) {
          items = sample();
          // «Subir»: a file whose audio language is unknown must be typed in
          if (upload)
            items.push({ id: 5, kind: "movie", folder: "/Users/demo/Descargas", original: "Colision.2026.2160p.mkv", proposed: "Colisión (2026) [tmdbid=1571955] 4k HDR10 [Atmos] [6ch] (h265).mkv", moves: [], title: "Colisión", year: 2026, season: -1, episodes: [], details: { ...det("2160p", "EAC3"), audio: [{ codec: "EAC3", channels: "6ch", language: "" }] }, candidates: [], chosen: cand("1571955", "Colisión", 2026, 1), auto_chosen: true, status: "error", problem: "no_language" });
        }
        return { ...state(), scan: { added: items.length - before, found_video, unreadable: (a.paths as string[]).filter((path) => path.includes("mock-unreadable")).length, limited: false } };
      }
      case "mr_clear": items = []; undo = []; return state();
      case "mr_remove": items = items.filter((i) => !(a.ids as number[]).includes(i.id)); return state();
      case "mr_choose": {
        const c = a.candidate as Record<string, unknown>;
        for (const i of items) if ((a.ids as number[]).includes(i.id)) Object.assign(i, { chosen: c, auto_chosen: false, status: "ready", proposed: `${c.title} (${c.year})/${c.title} (${c.year}) 1080p DTS.mkv` });
        return state();
      }
      case "mr_set_languages":
      case "up_set_languages": {
        const aliases: Record<string, string | undefined> = { español: "spa", castellano: "spa", es: "spa", en: "eng", lat: "lat", spa: "spa", eng: "eng", jpn: "jpn", fra: "fra", deu: "deu", ita: "ita", por: "por" };
        const langs = [...new Set((a.languages as string[]).map((language) => aliases[language.toLowerCase()]))];
        if (langs.includes(undefined)) throw "bad_language";
        const ids = cmd === "mr_set_languages" ? [a.id as number] : a.ids as number[];
        for (const item of items) {
          if (!ids.includes(item.id) || !langs.length) continue;
          if (cmd === "up_set_languages" && !a.replace && audioLanguages(item).length) continue;
          item.audio_languages = langs;
          if (item.problem === "no_language") Object.assign(item, { status: "ready", problem: null });
          if (item.proposed) item.proposed = item.proposed.replace(/(?: \[(?:[a-z]{3},? ?)+\])?\.mkv$/, ` [${langs.join(",")}].mkv`);
        }
        return state();
      }
      case "mr_set_details": {
        const m = a.details as { height: number; video_codec: string; hdr_format: string; audio: { codec: string; channels: number; language: string }[] };
        const i = items.find((x) => x.id === a.id);
        if (i) {
          const w = m.height >= 2160 ? 3840 : m.height >= 1440 ? 2560 : m.height >= 1080 ? 1920 : m.height >= 720 ? 1280 : m.height > 0 ? 720 : 0;
          const known = m.audio.some((t) => t.language.trim());
          Object.assign(i, {
            ...(known && i.problem === "no_language" ? { status: "ready", problem: null } : {}),
            details: { ...(i.details as object), manual: true, height: m.height, resolution: w ? `${w}x${m.height}` : "", video_format: m.height ? `${m.height}p` : "", video_codec: m.video_codec, hdr: m.hdr_format, audio: m.audio.map((t) => ({ codec: t.codec, channels: t.channels ? `${t.channels}ch` : "", language: t.language })) },
          });
        }
        return state();
      }
      case "mr_set_kind": { const i = items.find((x) => x.id === a.id); if (i) Object.assign(i, { kind: a.kind, chosen: null, status: "unidentified", proposed: null }); return state(); }
      case "mr_set_options": Object.assign(options, a.options); return state();
      case "mr_set_key": (keys as Record<string, boolean>)[a.kind as string] = !!(a.value as string).trim(); return state();
      case "mr_rename": {
        const ids = a.ids as number[];
        const now = Math.floor(Date.now() / 1000);
        undo = structuredClone(items.filter((i) => ids.includes(i.id) && i.status === "ready"));
        for (const i of items) {
          if (ids.includes(i.id) && i.status === "ready") {
            const toName = (i.proposed ?? "").split("/").pop() ?? i.original;
            history.unshift({
              timestamp: now,
              action: "rename",
              kind: i.kind,
              from: `${i.folder}/${i.original}`,
              to: `${i.folder}/${toName}`,
              tmdb_id: (i.chosen as { tmdb_id?: string } | null)?.tmdb_id || null,
              tvdb_id: (i.chosen as { tvdb_id?: string } | null)?.tvdb_id || null,
              match_source: "filename",
              warnings: [],
            });
            Object.assign(i, { status: "renamed", original: toName });
          }
        }
        return { report: { renamed: undo.length, skipped: 0, failed: [] }, state: state() };
      }
      case "mr_undo": {
        const n = undo.length;
        const now = Math.floor(Date.now() / 1000);
        for (const u of undo) {
          const cur = items.find((i) => i.id === u.id);
          if (cur) {
            history.unshift({
              timestamp: now,
              action: "undo",
              kind: u.kind,
              from: `${u.folder}/${cur.original}`,
              to: `${u.folder}/${u.original}`,
              tmdb_id: (u.chosen as { tmdb_id?: string } | null)?.tmdb_id || null,
              tvdb_id: (u.chosen as { tvdb_id?: string } | null)?.tvdb_id || null,
              match_source: null,
              warnings: [],
            });
          }
        }
        items = items.map((i) => undo.find((u) => i.id === u.id) ?? i);
        undo = [];
        return { report: { renamed: n, skipped: 0, failed: [] }, state: state() };
      }
      case "mr_history": return structuredClone(history.slice(0, Number(a?.limit ?? 100)));
      // «Subir» from an AllDebrid link or an NZB (mock only: see uploadMock)
      case "mock_add_remote": {
        const origin = a.origin as "alldebrid" | "nzb" | "disk";
        const id = Math.max(0, ...items.map((i) => i.id)) + 1;
        const archive = (a.archive as "rar" | "split" | undefined) ?? undefined;
        const added: Item[] = origin === "disk"
          ? [{ id, kind: "movie", origin, archive, folder: "Dune.Part.Two.2024.1080p", original: "Dune.Part.Two.2024.1080p.mkv", proposed: "Dune Parte dos (2024) 1080p EAC3.mkv", moves: [{ from: "Dune.Part.Two.2024.1080p/Dune.Part.Two.2024.1080p.mkv", to: "/b/d", from_name: "Dune.Part.Two.2024.1080p.mkv", to_name: "Dune Parte dos (2024) 1080p EAC3.mkv" }], title: "Dune: Parte dos", year: 2024, season: -1, episodes: [], details: { ...det("1080p", "EAC3"), size: 14.2e9 }, candidates: [cand("693134", "Dune: Parte dos", 2024, 1)], chosen: cand("693134", "Dune: Parte dos", 2024, 1), auto_chosen: true, status: "ready", problem: null }]
          : origin === "alldebrid"
          ? [{ id, kind: "movie", origin, folder: "Oppenheimer.2023.2160p.UHD.BluRay", original: "Oppenheimer.2023.2160p.UHD.BluRay.mkv", proposed: "Oppenheimer (2023) 2160p HDR10 DTS-HD MA.mkv", moves: [{ from: "Oppenheimer.2023.2160p.UHD.BluRay/Oppenheimer.2023.2160p.UHD.BluRay.mkv", to: "/b/o", from_name: "Oppenheimer.2023.2160p.UHD.BluRay.mkv", to_name: "Oppenheimer (2023) 2160p HDR10 DTS-HD MA.mkv" }], title: "Oppenheimer", year: 2023, season: -1, episodes: [], details: { ...det("2160p", "DTS-HD MA"), size: 61.3e9 }, candidates: [cand("872585", "Oppenheimer", 2023, 1)], chosen: cand("872585", "Oppenheimer", 2023, 1), auto_chosen: true, status: "ready", problem: null }]
          : [{ id, kind: "movie", origin, folder: "", original: "a8f3k2j1h9q7.mkv", proposed: "Perfect Days (2023) 1080p EAC3.mkv", moves: [{ from: "a8f3k2j1h9q7.mkv", to: "/b/p", from_name: "a8f3k2j1h9q7.mkv", to_name: "Perfect Days (2023) 1080p EAC3.mkv" }], title: "Perfect Days", year: 2023, season: -1, episodes: [], details: { ...det("1080p", "EAC3"), size: 7.9e9, container_title: "Perfect Days (2023)" }, match_source: "container_title", candidates: [cand("976893", "Perfect Days", 2023, 1)], chosen: cand("976893", "Perfect Days", 2023, 1), auto_chosen: true, status: "ready", problem: null }];
        const archives = a.archives as number;
        if (archive) for (const it of added) it.archive = archive;
        const names = a.names as string[] | undefined;
        if (names?.length) for (const it of added) it.original = names[0];
        if (a.needsLanguage) for (const it of added) Object.assign(it, { status: "error", problem: "no_language" });
        if (!a.none) items.push(...added);
        const added_ids = a.none ? [] : added.map((item) => item.id);
        return { added: added_ids.length, added_ids, archives, locked: (a.locked as number) ?? 0, state: state() };
      }
      default: return state();
    }
  };
}

/** «Subir»: uploads advance at ~400 MB/s after a short wait in the queue. */
function uploadMock(mr: (cmd: string, a: Record<string, unknown>) => unknown, joined: () => boolean, scenario: string | null) {
  type Up = { id: string; title: string; account: string | null; files: { name: string; folder: string[]; size: number }[]; total_bytes: number; started: number; cancelled: boolean; created_at: number; duplicate: boolean; pausedAt?: number; origin?: string | null; catalog_identity?: CatalogIdentity; publicationAttempts?: number; submitted?: boolean };
  let list: Up[] = [];
  const now = Math.floor(Date.now() / 1000);
  const dune: CatalogIdentity = { kind: "movie", tmdb_id: 693134, tvdb_id: null, season: null, episodes: [] };
  const review = (verified: boolean): PublicationReview => ({ verified, visible_in_api: verified, identification_confirmed: verified, unavailable: false });
  const duneVersion: CatalogVersion = {
    title: "Dune: Parte dos", year: 2024, season: null, episodes: [], resolution: "1080p", quality: "1080p WEB-DL",
    quality_extra: "WEB-DL", edition: null, hdr: null, video: "h264", audio: "spa, eng", audio_codecs: "EAC3", audio_channels: "5.1", subtitles: "spa, eng",
    media_info: null, size_bytes: 8.7e9, published_at: now - 86_400, publication: review(true),
  };
  if (["catalog", "catalog-offline", "catalog-unsupported", "publication-retry"].includes(scenario ?? "")) {
    list = (scenario === "publication-retry" ? ["review"] : ["verified", "review"]).map((id) => ({
      id, title: `Dune: Parte dos (2024) ${id === "verified" ? "1080p WEB-DL" : "2160p Remux"}`,
      account: null, files: [{ name: "Dune.mkv", folder: [], size: 8.7e9 }], total_bytes: 8.7e9,
      started: Date.now() - 3_600_000, created_at: now - 3600, cancelled: false, duplicate: false, catalog_identity: dune,
    }));
  }
  let n = 0;
  let addonConnected = false;
  let nextAddonSource = 0;
  let addonSource: number | null = null;
  const savedAddonKey = "reborn.mock.saved-addons";
  const savedAddons: StremioSavedAddon[] = JSON.parse(localStorage.getItem(savedAddonKey) ?? "[]");
  const mockAddon = {
    name: "Addon de prueba", types: ["movie", "series"], episode_catalog: true,
    catalogs: [
      { id: "movies", kind: "movie", name: "Películas", search: true, search_required: false },
      { id: "series", kind: "series", name: "Series", search: false, search_required: false },
    ],
  };
  function connectAddon() {
    addonConnected = true;
    addonSource = null;
    return mockAddon;
  }
  const downloads = new Map<string, () => void>();
  const view = (u: Up) => {
    const el = ((u.pausedAt ?? Date.now()) - u.started) / 1000;
    const sent = u.duplicate ? 0 : Math.max(0, Math.min(u.total_bytes, (el - 2) * 400e6));
    const missingArticle = scenario === "nzb-missing-article" && u.origin === "nzb" && el >= 2;
    const state = u.duplicate ? "duplicate" : u.cancelled ? "cancelled" : el < 2 ? "queued" : missingArticle ? "error" : sent >= u.total_bytes ? "done" : "running";
    const coordinator = state === "done" && joined() && scenario !== "found-after-upload" ? u.submitted ? "submitted" : scenario === "fallback" ? "unsupported" : scenario === "send-failed" || scenario === "publication-retry" ? "failed" : "submitted" : null;
    return {
      id: u.id, title: u.title, account: u.account, files: u.files, total_bytes: u.total_bytes, state, origin: u.origin ?? null, catalog_identity: u.catalog_identity,
      progress: { total_bytes: u.total_bytes, total_segments: 0, bytes_downloaded: sent, bytes_uploaded: sent, bytes_confirmed: sent, segments_confirmed: 0, segments_skipped: 0, post_retries: 0, connections_open: state === "running" ? 30 : 0 },
      nzb_available: state === "done" && coordinator !== "submitted",
      publication_retry_available: coordinator === "failed" || coordinator === "unsupported",
      manifest_path: state === "done" ? `/Users/demo/Library/Application Support/reborn/nzb/${u.title}.manifest.json` : null,
      paused: u.pausedAt != null && (state === "queued" || state === "running"),
      coordinator, error: state === "error" ? "transfer: source: content no longer available: NZB article missing (archive.part02.rar, segment 13)" : null, warnings: state === "done" && scenario === "fallback" ? ["duplicate_check_unsupported"] : state === "done" && scenario === "check-failed" ? ["duplicate_check_failed"] : state === "done" && scenario === "found-after-upload" ? ["duplicate_after_upload"] : [], created_at: u.created_at, finished_at: state === "done" || state === "duplicate" || state === "error" ? u.created_at : null,
    };
  };
  return (cmd: string, a: Record<string, unknown>) => {
    switch (cmd) {
      case "up_set_languages": return mr(cmd, a);
      case "lk_search": return a.kind === "series"
        ? [{ id: "tt5753856", kind: "series", name: "Dark", year: "2017–2020", poster: null }]
        : [{ id: "tt0068646", kind: "movie", name: "El padrino", year: "1972", poster: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='2' height='3'%3E%3Crect width='2' height='3' fill='%23753'/%3E%3C/svg%3E" }];
      case "lk_title": {
        const tmdb = Number(String(a.id).replace("tmdb:", "")) || 0;
        const known = requestsState.items.find((r) => r.tmdb_id === tmdb);
        if (tmdb === 603) throw "links_no_details";
        return a.kind === "series"
          ? { id: "tt5753856", kind: "series", name: known?.title ?? "Dark", year: "2017–2020", tmdb_id: tmdb || 70523, overview: "Serie de prueba.", poster: null, seasons: [1, 2, 3].map((season) => ({ season, episodes: [1, 2, 3, 4, 5, 51, 52, 53, 57, 58].map((episode) => ({ episode, name: `Capítulo ${episode}`, date: episode === 58 ? "2999-01-01" : "2017-12-01", tmdb: [[season, episode]], in_reborn: season === 1 && episode < 4 })) })), renumbered: false }
          : { id: "tt0068646", kind: "movie", name: known?.title ?? "El padrino", year: "1972", tmdb_id: tmdb || 238, overview: "Película de prueba.", poster: null, seasons: [], renumbered: false };
      }
      case "lk_poster": return null;
      case "lk_versions": {
        // every search gives new numbers; the 1080p one is never on AllDebrid
        const n = (mockLinkId += 10);
        const { episode } = a.query as { episode: number | null };
        return later({
          failed: [],
          versions: episode === 3 ? [] : [
            { id: n + 1, found_in: ["Torrentio"], release: "Prueba 2160p HDR Castellano", file: null, quality: "2160p HDR", resolution: 2160, audio: ["cast", "eng"], size: 21474836480, seeders: 12, torrent: true, cached: null, nebula: null, details: null, declared: false, warnings: [] },
            { id: n + 2, found_in: ["Peerflix"], release: "Prueba 1080p", file: null, quality: "1080p", resolution: 1080, audio: ["esp"], size: 4294967296, seeders: 3, torrent: true, cached: null, nebula: null, details: null, declared: false, warnings: [] },
            { id: n + 3, found_in: ["PeLis"], release: "Prueba 720p", file: null, quality: "720p", resolution: 720, audio: [], size: null, seeders: 0, torrent: false, cached: true, nebula: null, details: null, declared: false, warnings: [] },
            { id: n + 4, found_in: ["Nebula"], release: "Prueba.1080p.Nebula.mkv", file: null, quality: "1080p", resolution: 1080, audio: ["cast"], size: 104857600, seeders: 0, torrent: false, cached: true, nebula: `mock${n}`, details: "Prueba (1999) · 1 h 40 min · audio spa", declared: true, warnings: [] },
          ].filter((v) => (a.query as { providers: string[] }).providers.includes("nebula") || !v.nebula).filter((v) => v.found_in[0] !== "PeLis" || savedAddons.length > 0),
        }, 150);
      }
      case "lk_check": return later(Object.fromEntries((a.ids as number[]).map((id) => [id, id % 10 !== 2])), 300);
      case "lk_listen": return later({ duration: 5400, tracks: [{ track: 0, tag: "spa", codec: "AC3", channels: 6, language: (a.id as number) % 10 === 3 ? "en" : "es", probability: 0.98, votes: 2, samples: 2 }] }, 400);
      case "lk_send": return { sent: a.ids, failed: [], added: (a.ids as number[]).length, identified: (a.ids as number[]).length, skipped: [] };
      case "lk_direct": return later({ url: `https://example.com/video-${a.id}.mkv`, name: `Prueba ${a.id}.mkv`, size: 4294967296 }, 200);
      case "lk_magnets": return Object.fromEntries((a.ids as number[]).filter((id) => id % 10 < 3).map((id) => [id, `magnet:?xt=urn:btih:${String(id).padStart(40, "0")}`]));
      case "lk_nebula": case "lk_nebula_update": return { ready: true, updating: false, links: 128060, updated: Math.floor(Date.now() / 1000) - 3600 };
      case "lk_nebula_resolved": return null;
      case "lk_listener": case "lk_listener_remove": return { state: new URLSearchParams(location.search).has("listen") ? "ready" : "absent", download: 282046815, disk: 368085487, done: 0 };
      case "lk_listener_install": throw "listen_network";
      case "up_addon_list": return structuredClone(savedAddons);
      case "up_addon_connect": {
        addonConnected = false;
        addonSource = null;
        const url = String(a.manifestUrl).replace(/^stremio:/, "https:");
        if (!/^https:\/\/[^/]+.*\/manifest\.json(?:\?.*)?$/.test(url)) {
          throw "addon_url_invalid";
        }
        const addon = connectAddon();
        return crypto.subtle.digest("SHA-256", new TextEncoder().encode(url)).then((digest) => {
          const id = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
          const saved = { id, name: url.startsWith("https://pelis-addon.com/") ? "PeLis" : url.includes("peerflix") ? "Peerflix" : addon.name };
          if (!savedAddons.some((item) => item.id === id)) savedAddons.unshift(saved);
          localStorage.setItem(savedAddonKey, JSON.stringify(savedAddons));
          return { addon, saved };
        });
      }
      case "up_addon_open":
        if (!savedAddons.some((item) => item.id === a.id)) throw "addon_store_missing";
        return connectAddon();
      case "up_addon_remove": {
        const index = savedAddons.findIndex((item) => item.id === a.id);
        if (index < 0) throw "addon_store_missing";
        savedAddons.splice(index, 1);
        localStorage.setItem(savedAddonKey, JSON.stringify(savedAddons));
        return;
      }
      case "up_addon_catalog": {
        if (!addonConnected) throw "addon_selection_invalid";
        const titles = a.kind === "series"
          ? [{ id: "demo:series:42", name: "Serie de prueba", poster_id: 0 }]
          : [
              { id: "tt27503384", name: "Perfect Days", poster_id: 1 },
              ...Array.from({ length: 28 }, (_, i) => ({ id: `demo:movie:${i + 1}`, name: `Película de prueba ${i + 1}` })),
            ];
        const search = String(a.search ?? "").toLowerCase();
        return titles.filter((title) => title.name.toLowerCase().includes(search));
      }
      case "up_addon_poster":
        return a.posterId === 0 || a.posterId === 1
          ? "data:image/gif;base64,R0lGODlhAQABAIAAAGZm/wAAACH5BAAAAAAALAAAAAABAAEAAAICRAEAOw=="
          : null;
      case "up_addon_episodes":
        if (!addonConnected) throw "addon_selection_invalid";
        return [{ id: "demo:episode:234", title: "Episodio piloto", season: 1, episode: 1 }];
      case "up_addon_streams":
        if (!addonConnected) throw "addon_selection_invalid";
        addonSource = a.id === "unsupported" ? null : nextAddonSource++;
        return {
          streams: addonSource == null ? [] : [{ id: addonSource, name: "1080p", description: "Archivo de vídeo · HTTPS" }],
          unsupported: 1,
        };
      case "up_add_addon_stream":
        if (addonSource === null || addonSource !== a.streamId) throw "addon_selection_invalid";
        return mr("mock_add_remote", { origin: "direct", archives: 0 });
      case "up_catalog_versions": {
        if (!joined() || scenario === "catalog-unsupported") return null;
        if (scenario === "catalog-offline") throw "coordinator offline";
        const offset = Number(a.offset ?? 0);
        return { results: (a.queries as CatalogIdentity[]).map((query) => ({
          versions: query.tmdb_id === dune.tmdb_id ? [
            duneVersion,
            { ...duneVersion, resolution: "2160p", quality: "2160p Remux", quality_extra: "Remux", hdr: "DV HDR10", video: "h265", size_bytes: 56e9, publication: review(false) },
            { ...duneVersion, resolution: "2160p", quality: "2160p WEB-DL", hdr: "HDR10+", video: "h265", size_bytes: 21e9 },
          ].slice(offset) : [],
          has_more: false,
        })) };
      }
      case "up_publication_status": {
        if (!joined() || scenario === "catalog-unsupported") return null;
        if (scenario === "catalog-offline") throw "coordinator offline";
        const requested = a.jobIds as string[];
        return { publications: list.filter((upload) => requested.includes(upload.id) && view(upload).coordinator === "submitted")
          .map((upload) => ({ job_id: upload.id, publication: review(upload.id === "verified" || (upload.id !== "review" && Date.now() - upload.started > 60_000)) })) };
      }
      case "up_cancel_direct_download": {
        const cancel = downloads.get(String(a.downloadId));
        cancel?.();
        return !!cancel;
      }
      case "up_start": {
        const st = mr("mr_state", {}) as { items: RenameItem[] };
        const started: number[] = [];
        const failed: [number, string][] = [];
        for (const id of a.ids as number[]) {
          const it = st.items.find((i) => i.id === id);
          if (!it || it.status !== "ready" || !it.proposed) { failed.push([id, "not_ready"]); continue; }
          const name = it.proposed.split("/").pop()!;
          const stem = name.replace(/\.[^.]+$/, "");
          const show = it.chosen ? `${it.chosen.title} (${it.chosen.year}) [tvdbid=412]` : it.title;
          const folder = it.kind === "tv" ? [show, "Temporada 2 1080p"] : [];
          list.push({ id: `u${++n}`, title: it.kind === "tv" ? `${show} - ${stem}` : stem, account: typeof a.account === "string" ? a.account : null, files: [{ name, folder, size: it.details.size }], total_bytes: it.details.size, started: scenario === "duplicate" ? Date.now() - 10_000 : Date.now(), cancelled: false, created_at: Math.floor(Date.now() / 1000), duplicate: scenario === "duplicate", origin: it.origin ?? null, catalog_identity: it.catalog_identity });
          started.push(id);
        }
        return { started, failed, state: mr("mr_remove", { ids: started }) };
      }
      case "up_list": return list.map(view).reverse();
      case "up_retry_publication": {
        const u = list.find((x) => x.id === a.id);
        if (!u || !view(u).publication_retry_available) throw "publication_unavailable";
        u.publicationAttempts = (u.publicationAttempts ?? 0) + 1;
        return new Promise((resolve) => setTimeout(() => {
          if (scenario !== "publication-retry" || u.publicationAttempts! > 1) u.submitted = true;
          resolve(u.submitted ? "submitted" : "failed");
        }, 500));
      }
      case "up_preview": {
        const it = (mr("mr_state", {}) as { items: RenameItem[] }).items.find((i) => i.id === a.id);
        if (!it) throw "item_not_found";
        if (it.origin === "browser") throw "preview_unavailable";
        const report = it.origin || it.archive
          ? { player: "default", url: `http://127.0.0.1:53127/preview/${"7f".repeat(32)}/${it.original.replace(/[^A-Za-z0-9._-]/g, "_")}` }
          : { player: "vlc", url: null };
        return new Promise((resolve) => setTimeout(() => resolve(report), it.origin ? 900 : 200));
      }
      case "up_nzb": return list.some((u) => u.id === a.id) ? "<?xml version=\"1.0\"?><nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"></nzb>" : null;
      case "up_pause": {
        const u = list.find((x) => x.id === a.id);
        if (!u || !["queued", "running"].includes(view(u).state)) return false;
        if (a.paused && u.pausedAt == null) u.pausedAt = Date.now();
        if (!a.paused && u.pausedAt != null) { u.started += Date.now() - u.pausedAt; u.pausedAt = undefined; }
        return true;
      }
      case "up_cancel": { const u = list.find((x) => x.id === a.id); if (u) u.cancelled = true; return !!u; }
      case "up_fresh": {
        const u = list.find((x) => x.id === a.id);
        if (!u || ["queued", "running"].includes(view(u).state)) throw "already_uploading";
        list.push({ ...u, id: `u${++n}`, started: Date.now(), cancelled: false, created_at: Math.floor(Date.now() / 1000), duplicate: false, pausedAt: undefined, submitted: undefined, publicationAttempts: undefined });
        return list[list.length - 1].id;
      }
      case "up_dismiss": { const before = list.length; list = list.filter((x) => x.id !== a.id || ["queued", "running"].includes(view(x).state)); return list.length !== before; }
      // Links named "lock" hold an encrypted archive (password "pw").
      case "up_add_link": {
        const link = String(a.link);
        const origin = a.direct ? "direct" : "alldebrid";
        const sevenZip = /\.7z(?:\.\d{3,4})?(?:\s|$)/i.test(link);
        if (link.includes("mock-7z-pack") && new Set(link.trim().split(/\s+/)).size < 13) {
          const result = mr("mock_add_remote", { origin, archives: 0, none: true }) as object;
          return { ...result, incomplete: ["mock-7z-pack.7z"] };
        }
        if (a.direct) {
          if (/direct-invalid/i.test(link)) throw "direct_link_invalid";
          if (/direct-page/i.test(link)) throw "direct_link_not_file";
          if (/direct-size/i.test(link)) throw "direct_size_unknown";
          if (/direct-missing/i.test(link)) throw "direct_link_missing";
        }
        if (sevenZip || (a.direct && /direct-ranges/i.test(link))) {
            if (!a.allowDownload) throw sevenZip ? "archive_7z_download_required" : "direct_ranges_required";
            const download = a.download as { id: string; progress: { onmessage: (value: DirectDownloadProgress) => void } } | undefined;
            return new Promise((resolve, reject) => {
              const total_bytes = 66_000_000_000;
              let downloaded_bytes = 0;
              const tick = setInterval(() => {
                downloaded_bytes = Math.min(downloaded_bytes + 4_000_000_000, total_bytes);
                download?.progress.onmessage({ downloaded_bytes, total_bytes, bytes_per_second: 10_000_000_000 });
                if (downloaded_bytes < total_bytes) return;
                clearInterval(tick);
                if (download) downloads.delete(download.id);
                const locked = (link.includes("direct-ranges-lock") || (sevenZip && link.includes("lock"))) && a.password !== "pw";
                const streamed = link.split(/\s+/).some((url) => /\.mkv$/i.test(url))
                  ? mr("mock_add_remote", { origin: "direct", archives: 0 }) as { added: number; added_ids: number[] }
                  : { added: 0, added_ids: [] };
                const saved = mr("mock_add_remote", {
                  origin: "disk", archive: sevenZip ? undefined : link.includes("direct-ranges.zip") ? "zip" : "rar", archives: 0,
                  locked: locked ? 1 : 0, none: locked, needsLanguage: link.includes("direct-ranges-review"),
                }) as { added: number; added_ids: number[]; state: unknown };
                resolve({
                  ...saved,
                  added: streamed.added + saved.added,
                  added_ids: [...streamed.added_ids, ...saved.added_ids],
                  downloaded_ids: saved.added_ids,
                  downloaded_path: sevenZip ? `/mock/downloads/pack.7z${locked ? "-lock" : ""}/` : locked ? "/mock/downloads/direct-ranges-lock/" : "/mock/downloads/direct-ranges/",
                });
              }, 400);
              if (download) downloads.set(download.id, () => {
                clearInterval(tick);
                downloads.delete(download.id);
                reject("download_cancelled");
              });
            });
        }
        if (link.includes("bad")) throw a.direct ? "direct_link_invalid" : "unsupported_link";
        // Scenario for the manual-upload UI: first link alone reports a
        // missing RAR volume; adding both fictional links completes the set.
        if (link.includes("mock-incomplete-part1")) {
          const complete = link.includes("mock-incomplete-part2");
          const result = mr("mock_add_remote", { origin, archive: "rar", archives: 0, none: !complete }) as { state: unknown; added: number; archives: number; locked?: number };
          return new Promise((ok) => setTimeout(() => ok(complete ? result : { ...result, incomplete: ["Viaje por el Caribe.part1.rar"] }), 900));
        }
        const lockedOut = link.includes("lock") && a.password !== "pw";
        const archive = a.direct && link.includes(".001") ? "split" : /zip/i.test(link) ? "zip" : /rar|lock/i.test(link) ? "rar" : undefined;
        const none = lockedOut || link.includes("7z");
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin, archive, archives: link.includes("7z") ? 1 : 0, locked: lockedOut ? 1 : 0, none })), 900));
      }
      // like the real NZBs with a password: RAR volumes opened with it
      // one named "COMPLETE" is a full disc: only an .iso inside
      // Telegram files chosen in a search (see telegramMock)
      case "up_add_telegram": {
        const files = a.files as { name: string }[];
        if (!files.length) throw "telegram_nothing_selected";
        const split = files.some((f) => /\.\d{3}$/.test(f.name));
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin: "telegram", archive: split ? "split" : undefined, archives: files.filter((f) => f.name.endsWith(".7z")).length })), 700));
      }
      // web interface: files of this computer read through the browser
      case "up_add_browser": {
        const files = a.files as { name: string }[];
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin: "browser", names: files.map((f) => f.name) })), 600));
      }
      case "browser_status":
        return { connected: 1, waiting: new URLSearchParams(location.search).has("waiting") ? [{ name: "Dune.Part.Two.2024.2160p.mkv", size: 18.4e9, fingerprint: "00112233445566778899aabbccddeeff" }] : [] };
      // web interface: an NZB sent from the browser
      case "up_add_nzb_upload":
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin: "nzb" })), 500));
      case "up_add_nzb": {
        const disc = (a.paths as string[]).some((p) => p.includes("COMPLETE"));
        if (disc) return new Promise((ok) => setTimeout(() => ok({ ...(mr("mock_add_remote", { origin: "nzb", archives: 0, none: true }) as object), skipped: ["Movie.2026.COMPLETE.UHD.BLURAY.iso"] }), 900));
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin: "nzb", archive: "rar", archives: 0 })), 900));
      }
      // archives under the dropped paths: a path with "rar" or "001" holds a
      // set; one with "lock" is encrypted (password "pw")
      case "up_add_archives": {
        const paths = (a.paths as string[]).join(" ");
        if (!/rar|001|lock|\.7z/.test(paths)) return mr("mock_add_remote", { origin: "disk", archives: 0, none: true });
        const lockedOut = paths.includes("lock") && a.password !== "pw";
        return new Promise((ok) => setTimeout(() => ok(mr("mock_add_remote", { origin: "disk", archive: paths.includes(".7z") ? undefined : paths.includes("001") ? "split" : "rar", archives: 0, locked: lockedOut ? 1 : 0, none: lockedOut })), 600));
      }
      default: return null;
    }
  };
}

/** Upload folders of a server (`?web=1`); `?roots=none` has none. */
function fsMock(a: Record<string, unknown>) {
  const none = new URLSearchParams(location.search).get("roots") === "none";
  const tree: Record<string, { name: string; dir: boolean; size: number }[]> = {
    "/data/subir": [{ name: "Pelis", dir: true, size: 0 }, { name: "Series", dir: true, size: 0 }, { name: "Notas.txt", dir: false, size: 812 }],
    "/data/subir/Pelis": [{ name: "Dune.Part.Two.2024.2160p.mkv", dir: false, size: 18.4e9 }, { name: "Alien.1979.1080p.mkv", dir: false, size: 9.1e9 }],
    "/data/subir/Series": [{ name: "The.Bear.S02", dir: true, size: 0 }],
    "/data/subir/Series/The.Bear.S02": [{ name: "The.Bear.S02E01.mkv", dir: false, size: 1.2e9 }],
  };
  const path = (a.path as string | null) ?? null;
  if (!path) return { path: null, parent: null, entries: none ? [] : [{ name: "/data/subir", path: "/data/subir", dir: true, size: 0 }], truncated: false };
  const entries = tree[path];
  if (!entries) return Promise.reject("path_outside_upload_folders");
  const parent = path === "/data/subir" ? null : path.slice(0, path.lastIndexOf("/"));
  return { path, parent, entries: entries.map((e) => ({ ...e, path: `${path}/${e.name}` })), truncated: false };
}

/** Telegram: `?telegram=linked` starts linked, `?telegram=none` without
 * app values. The QR is scanned after two polls; phone code 12345 links,
 * 00000 asks for the password «pw». */
const telegramState = (() => {
  const q = new URLSearchParams(typeof location === "undefined" ? "" : location.search);
  const mode = q.get("telegram");
  return { api: mode !== "none", linked: mode === "linked", polls: 0, step: null as string | null };
})();
function telegramMock(cmd: string, a: Record<string, unknown>) {
  const st = telegramState;
  const account = { id: "777000", name: "Demo Reborn", username: "demo_reborn" };
  const svg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 21 21" width="200" height="200"><rect width="21" height="21" fill="#fff"/><path d="M1 1h7v7H1zM13 1h7v7h-7zM1 13h7v7H1zM10 10h2v2h-2zM14 14h3v3h-3z" fill="#000"/></svg>';
  const wait = <T,>(v: T, ms = 500) => new Promise<T>((ok) => setTimeout(() => ok(v), ms));
  const fail = (code: string, ms = 500) => new Promise((_, no) => setTimeout(() => no(code), ms));
  const files = [
    ["Dune.Part.Two.2024.1080p.WEB-DL.mkv", 7.9e9, "Cine HD"],
    ["Dune.Part.Two.2024.2160p.mkv.001", 4e9, "Cine 4K"],
    ["Dune.Part.Two.2024.2160p.mkv.002", 3.2e9, "Cine 4K"],
    ["Dune.1984.1080p.BluRay.mkv", 9.1e9, "Clásicos"],
    ["Dune.extras.7z", 1.2e9, "Cine HD"],
  ] as const;
  switch (cmd) {
    case "tg_status": return wait({ api_configured: st.api, api_id: st.api ? 1234567 : null, linked: st.linked, account: st.linked ? account : null }, 150);
    case "tg_set_api": st.api = true; return wait(null);
    case "tg_forget": st.api = false; st.linked = false; return wait(null);
    case "tg_logout": st.linked = false; return wait(null);
    case "tg_login_cancel": st.step = null; st.polls = 0; return null;
    case "tg_login_qr": {
      st.step = "qr";
      if (++st.polls > 2) { st.linked = true; st.polls = 0; st.step = null; return wait({ step: "done", account }); }
      return wait({ step: "qr", url: "tg://login?token=demo", svg, expires: Math.floor(Date.now() / 1000) + 30 });
    }
    case "tg_login_phone": return String(a.phone).replace(/\D/g, "").length < 6 ? fail("telegram_phone_invalid") : wait({ step: "code" });
    case "tg_login_code": {
      const code = String(a.code).trim();
      if (code === "12345") { st.linked = true; return wait({ step: "done", account }); }
      if (code === "00000") return wait({ step: "password", hint: "mascota", wrong: false });
      return fail("telegram_code_invalid");
    }
    case "tg_login_password":
      if (a.password === "pw") { st.linked = true; return wait({ step: "done", account }); }
      return wait({ step: "password", hint: "mascota", wrong: true });
    case "tg_search": {
      if (!st.linked) return fail("telegram_not_linked");
      const q = String(a.query).toLowerCase().replace(/[\s.]+/g, ".");
      const all = files.filter(([n]) => n.toLowerCase().includes(q)).map(([name, size, chat], i) => ({
        file: { peer: { kind: "channel", id: String(100 + i), access_hash: "9007199254740993" }, msg_id: 10 + i, doc_id: String(5000 + i), access_hash: "18014398509481985", file_reference: "ab", dc_id: 4, size, name },
        chat, date: Math.floor(Date.now() / 1000) - i * 86400 * 3, mime: "video/x-matroska", caption: null,
      }));
      const from = a.cursor ? Number(a.cursor) : 0;
      const page = all.slice(from, from + 3);
      return wait({ results: page, next: from + 3 < all.length ? String(from + 3) : null }, 700);
    }
    default: return null;
  }
}

/** «Peticiones»: a few requests; `?requests=unauthorized` acts as an unknown worker. */
let mockLinkId = 0;
const later = <T,>(v: T, ms: number) => new Promise<T>((ok) => setTimeout(() => ok(v), ms));

function requestsMock(cmd: string, a: Record<string, unknown>, joined: () => boolean, scenario: string | null) {
  const st = requestsState;
  if (!joined()) throw "requests_not_joined";
  if (scenario === "unauthorized") throw "requests_unauthorized";
  switch (cmd) {
    case "rq_me": return { label: "zeta", uploader: true };
    case "rq_list": {
      const q = a.query as { status?: string; kind?: string; q?: string; tmdb?: number[]; offset?: number };
      const statuses = q.status === "done" || q.status === "in_progress" || q.status === "check_id" ? [q.status] : ["pending", "in_progress"];
      const items = st.items
        .filter((r) => statuses.includes(r.status))
        .filter((r) => !q.kind || r.type === q.kind)
        .filter((r) => !q.q || (r.title ?? "").toLowerCase().includes(q.q.toLowerCase()))
        .filter((r) => !q.tmdb?.length || q.tmdb.includes(r.tmdb_id))
        .sort((x, y) => y.votes - x.votes);
      return structuredClone({ total: items.length, items: items.slice(q.offset ?? 0, (q.offset ?? 0) + 200) });
    }
    case "rq_titles": {
      const q = a.query as { status?: string; kind?: string; q?: string; offset?: number };
      const statuses = q.status === "done" || q.status === "in_progress" || q.status === "check_id" ? [q.status] : ["pending", "in_progress"];
      const rows = st.items
        .filter((r) => statuses.includes(r.status))
        .filter((r) => !q.kind || r.type === q.kind)
        .filter((r) => !q.q || (r.title ?? "").toLowerCase().includes(q.q.toLowerCase()));
      const groups = new Map<string, typeof rows>();
      for (const r of rows) groups.set(`${r.type}:${r.tmdb_id}`, [...(groups.get(`${r.type}:${r.tmdb_id}`) ?? []), r]);
      const items = [...groups.values()]
        .map((rs) => ({ type: rs[0]!.type, tmdb_id: rs[0]!.tmdb_id, title: rs[0]!.title, year: rs[0]!.year, poster: null, votes: rs.reduce((n, r) => n + r.votes, 0), requests: rs.sort((x, y) => (x.season ?? -1) - (y.season ?? -1) || (x.episode ?? -1) - (y.episode ?? -1)) }))
        .sort((x, y) => y.votes - x.votes);
      // ?many=130 fills the list, to see its pages
      const more = q.status === "open" && !q.q && !q.kind ? Number(new URLSearchParams(location.search).get("many")) || 0 : 0;
      for (let n = 1; n <= more; n++) items.push({ ...items[0]!, tmdb_id: 900000 + n, title: `Título ${n}`, votes: 0, requests: items[0]!.requests.map((r) => ({ ...r, id: 900000 + n, tmdb_id: 900000 + n, title: `Título ${n}` })) });
      return structuredClone({ total: items.length, items: items.slice(q.offset ?? 0, (q.offset ?? 0) + 40) });
    }
    case "rq_title": {
      const rs = st.items.filter((r) => r.type === a.kind && r.tmdb_id === a.tmdbId).sort((x, y) => (x.season ?? -1) - (y.season ?? -1) || (x.episode ?? -1) - (y.episode ?? -1));
      if (!rs.length) throw "requests_not_found";
      return structuredClone({ type: rs[0]!.type, tmdb_id: rs[0]!.tmdb_id, title: rs[0]!.title, year: rs[0]!.year, poster: null, votes: rs.reduce((n, r) => n + r.votes, 0), requests: rs, info: requestsSheet(String(a.kind), Number(a.tmdbId)) });
    }
    case "rq_episodes": {
      const n = Number(a.tmdbId) === 65733 ? 24 : 70;
      return {
        episodes: Array.from({ length: n }, (_, i) => ({ episode: i + 1, name: `Episodio ${i + 1} de la temporada ${a.season}`, air_date: null })),
        have: Number(a.tmdbId) === 65733 ? [1, 2, 3] : null,
      };
    }
    case "rq_set_status_many": {
      const out = { changed: [] as number[], skipped: [] as number[] };
      // single episodes of a series asked for whole become their own request
      const ids = [...(a.ids as number[])];
      for (const x of (a.episodes as { season: number; episode: number }[] | undefined) ?? []) {
        const whole = st.items.find((w) => w.type === "series" && w.tmdb_id === a.tmdbId && w.episode === null && (w.season === null || w.season === x.season) && w.status !== "done");
        if (!whole) continue;
        let one = st.items.find((w) => w.type === "series" && w.tmdb_id === a.tmdbId && w.season === x.season && w.episode === x.episode);
        if (!one) {
          one = { ...whole, id: Math.max(...st.items.map((w) => w.id)) + 1, season: x.season, episode: x.episode, votes: 0, status: "pending", handled_by: null, mine: false };
          st.items.push(one);
        }
        ids.push(one.id);
      }
      for (const id of ids) {
        const r = st.items.find((x) => x.id === id);
        if (!r || (r.status === "in_progress" && !r.mine)) {
          out.skipped.push(id);
          continue;
        }
        r.status = a.status as typeof r.status;
        r.mine = a.status === "in_progress";
        r.handled_by = a.status === "pending" ? null : "zeta";
        out.changed.push(id);
      }
      return out;
    }
    case "rq_catalog": {
      const q = String(a.q).toLowerCase().replace(/[\s.]+/g, ".");
      if (q.length < 2) throw "requests_invalid";
      const items = catalogVersions.filter((v) => v.name.toLowerCase().includes(q) && (!a.kind || v.kind === a.kind));
      return new Promise((ok) => setTimeout(() => ok(structuredClone({ items })), 300));
    }
    case "rq_reports": {
      const q = a.query as { status?: string; kind?: string; q?: string; offset?: number };
      const statuses = q.status === "resolved" ? ["resolved"] : q.status === "dismissed" ? ["dismissed"] : ["open", "in_review"];
      const text = q.q?.toLowerCase();
      const items = reportsState
        .filter((r) => statuses.includes(r.status))
        .filter((r) => !q.kind || r.type === q.kind)
        .filter((r) => !text || (r.title ?? "").toLowerCase().includes(text) || (r.release ?? "").toLowerCase().includes(text))
        .sort((x, y) => Number(y.status === "in_review") - Number(x.status === "in_review") || y.votes - x.votes);
      return structuredClone({ total: items.length, items: items.slice(q.offset ?? 0, (q.offset ?? 0) + 40) });
    }
    case "rq_report": {
      const n = a.report as { release_id?: string; untitled?: boolean; subject?: string; reason: string; detail?: string; nick?: string };
      const now = Math.floor(Date.now() / 1000);
      if (n.untitled || n.reason === "other") if (!n.detail?.trim()) throw "requests_invalid";
      const v = n.release_id ? catalogVersions.find((x) => x.id === n.release_id) : null;
      if (n.release_id && !v) throw "requests_search_again";
      const twin = v && n.reason !== "other" ? reportsState.find((r) => r.release_id === v.id && r.reason === n.reason && (r.status === "open" || r.status === "in_review")) : null;
      if (twin) {
        twin.votes++;
        return structuredClone({ report: twin, created: false, counted: true });
      }
      const r: MockReport = {
        id: Math.max(0, ...reportsState.map((x) => x.id)) + 1,
        type: v ? v.kind : null, tmdb_id: v?.tmdb_id ?? null, season: v?.season ?? null, episode: v?.episode ?? null,
        reason: n.reason as MockReport["reason"], release: v?.name ?? null, release_id: v?.id ?? null, detail: n.detail ?? null,
        status: "open", votes: 1, nick: n.nick ?? null, title: v ? v.show : (n.subject ?? null), year: v?.year ?? null, poster: null,
        note: null, handled_by: null, mine: false, created_at: now, updated_at: now,
      };
      reportsState.push(r);
      return structuredClone({ report: r, created: true, counted: true });
    }
    case "rq_report_vote": {
      const r = reportsState.find((x) => x.id === a.id);
      if (!r) throw "requests_not_found";
      const counted = r.status === "open" || r.status === "in_review";
      if (counted) r.votes++;
      return structuredClone({ report: r, created: false, counted });
    }
    case "rq_report_status": {
      const r = reportsState.find((x) => x.id === a.id);
      if (!r) throw "requests_not_found";
      if (r.status === "in_review" && !r.mine) throw "requests_taken";
      r.status = a.status as MockReport["status"];
      r.mine = a.status === "in_review";
      r.handled_by = a.status === "open" ? null : "zeta";
      if (a.note !== null && a.note !== undefined) r.note = String(a.note) || null;
      return null;
    }
    case "rq_set_status": {
      const r = st.items.find((x) => x.id === a.id);
      if (!r) throw "requests_not_found";
      if (r.status === "in_progress" && !r.mine) throw "requests_taken";
      r.status = a.status as typeof r.status;
      r.mine = a.status === "in_progress";
      r.handled_by = a.status === "pending" ? null : "zeta";
      return null;
    }
    default: return null;
  }
}

const catalogVersions = [
  { id: "v1", name: "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1", kind: "movie", tmdb_id: 693134, season: null, episode: null, show: "Dune: Parte dos", year: 2024, size: 7.9e9, resolution: "1080p", language: "spa,eng" },
  { id: "v2", name: "Dune.Part.Two.2024.2160p.HDR", kind: "movie", tmdb_id: 693134, season: null, episode: null, show: "Dune: Parte dos", year: 2024, size: 21e9, resolution: "2160p", language: "spa,eng" },
  { id: "v3", name: "The.Bear.S03E02.1080p.WEB", kind: "series", tmdb_id: 136315, season: 3, episode: 2, show: "The Bear", year: 2022, size: 1.6e9, resolution: "1080p", language: "spa" },
  { id: "v4", name: "The.Bear.S02.720p.pack", kind: "series", tmdb_id: 136315, season: 2, episode: null, show: "The Bear", year: 2022, size: 9e9, resolution: "720p", language: "spa,eng" },
] as const;

type MockReport = {
  id: number; type: "movie" | "series" | null; tmdb_id: number | null; season: number | null; episode: number | null;
  reason: "unavailable" | "wrong" | "advert" | "audio" | "subtitles" | "quality" | "other"; release: string | null; release_id: string | null;
  detail: string | null; status: "open" | "in_review" | "resolved" | "dismissed"; votes: number; nick: string | null; title: string | null;
  year: number | null; poster: string | null; note: string | null; handled_by: string | null; mine: boolean; created_at: number; updated_at: number;
};
const reportsState: MockReport[] = (() => {
  const now = Math.floor(Date.now() / 1000);
  const base = { season: null, episode: null, poster: null, note: null, handled_by: null, mine: false, nick: null, detail: null, created_at: now - 7200, updated_at: now - 3600 };
  return [
    { ...base, id: 1, type: "movie", tmdb_id: 693134, reason: "advert", release: "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1", release_id: "v1", detail: "A los pocos segundos sale el anuncio de AllDebrid en bucle.", status: "open", votes: 4, nick: "Eva", title: "Dune: Parte dos", year: 2024 },
    { ...base, id: 2, type: "series", tmdb_id: 136315, season: 3, episode: 2, reason: "audio", release: "The.Bear.S03E02.1080p.WEB", release_id: "v3", detail: "Solo trae audio en inglés.", status: "in_review", votes: 1, title: "The Bear", year: 2022, handled_by: "kiko88" },
    { ...base, id: 3, type: null, tmdb_id: null, reason: "unavailable", release: null, release_id: null, detail: "No aparece en el catálogo aunque se anunció la subida.", status: "open", votes: 2, title: "Los Simpson temporada 35", year: null },
    { ...base, id: 4, type: "movie", tmdb_id: 348, reason: "quality", release: "Alien.1979.720p", release_id: null, detail: null, status: "resolved", votes: 1, title: "Alien, el octavo pasajero", year: 1979, note: "Subida una versión nueva en 1080p.", handled_by: "zeta" },
  ];
})();

const requestsState = (() => {
  const now = Math.floor(Date.now() / 1000);
  type R = { id: number; type: "movie" | "series"; tmdb_id: number; season: number | null; episode: number | null; status: "pending" | "in_progress" | "check_id" | "done"; votes: number; title: string; year: number; poster: string | null; note: string | null; handled_by: string | null; source: string | null; mine: boolean; created_at: number; updated_at: number };
  const r = (id: number, type: R["type"], tmdb_id: number, title: string, year: number, votes: number, extra: Partial<R> = {}): R => ({
    id, type, tmdb_id, season: null, episode: null, status: "pending", votes, title, year, poster: null, note: null, handled_by: null, source: null, mine: false, created_at: now - id * 3600, updated_at: now - id * 600, ...extra,
  });
  return {
    items: [
      r(1, "movie", 693134, "Dune: Parte dos", 2024, 14),
      r(2, "series", 136315, "The Bear", 2022, 9, { season: 3 }),
      r(3, "movie", 348, "Alien, el octavo pasajero", 1979, 6, { status: "in_progress", handled_by: "kiko88" }),
      r(4, "series", 1399, "Juego de tronos", 2011, 4, { season: 2, episode: 5, status: "in_progress", handled_by: "zeta", mine: true }),
      r(5, "movie", 603, "Matrix", 1999, 0, { source: "Moria", note: "Enlaces caídos" }),
      r(6, "movie", 27205, "Origen", 2010, 3, { status: "done", handled_by: "n0va" }),
      // a series missing from Moria, one request per episode
      ...[1, 2, 3, 7, 8].map((e, i) => r(20 + i, "series", 82, "Animaniacs", 1993, 0, { season: 1, episode: 50 + e, source: "Moria", note: "Enlace de Moria caído" })),
      ...[4, 5].map((e, i) => r(30 + i, "series", 82, "Animaniacs", 1993, 0, { season: 2, episode: e, source: "Moria", note: "Enlace de Moria caído", ...(i === 0 ? { status: "in_progress" as const, handled_by: "kiko88" } : {}) })),
      r(40, "series", 82, "Animaniacs", 1993, 0, { season: 3, episode: 1, status: "check_id", source: "Moria", note: "El enlace de Moria es el mismo fichero que Reborn tiene como serie TMDB 4 T1E1: revisar" }),
      // Moria's file is in Reborn under another id: «Revisar id», nothing to upload
      ...[1, 2, 3].map((e) => r(60 + e, "series", 61389, "Los Caballeros del Zodiaco: El Lienzo Perdido", 2009, 0, { season: 1, episode: e, status: "check_id", source: "Moria", note: `El enlace de Moria es el mismo fichero que Reborn tiene como serie TMDB 42444 T7E${e}: revisar` })),
      // a series asked for whole: every episode can be picked
      r(50, "series", 65733, "Doraemon, el gato cósmico", 2005, 10),
    ],
  };
})();

const requestsSheet = (type: string, id: number) =>
  id === 82
    ? { title: "Animaniacs", original_title: "Animaniacs", year: 1993, poster: null, backdrop: null, overview: "Yakko, Wakko y Dot, los hermanos Warner, escapan de la torre de agua del estudio y siembran el caos.", tagline: null, genres: ["Animación", "Comedia", "Familia"], rating: 8.1, runtime: 22, status: "Ended", imdb_id: "tt0105941", seasons: [{ season: 1, name: "Temporada 1", episodes: 65 }, { season: 2, name: "Temporada 2", episodes: 4 }, { season: 3, name: "Temporada 3", episodes: 13 }] }
    : id === 65733
      ? { title: "Doraemon, el gato cósmico", original_title: "ドラえもん", year: 2005, overview: "Doraemon es un gato robot cósmico que viene del futuro.", genres: ["Animación", "Comedia"], rating: 8, runtime: 11, status: "Returning Series", imdb_id: null, seasons: [{ season: 1, name: "Temporada 1", episodes: 24 }, { season: 2, name: "Temporada 2", episodes: 24 }] }
    : type === "movie" && id === 693134
      ? { title: "Dune: Parte dos", original_title: "Dune: Part Two", year: 2024, overview: "Paul Atreides se une a los Fremen.", genres: ["Ciencia ficción", "Aventura"], rating: 8.2, runtime: 167, status: "Released", imdb_id: "tt15239678", seasons: [] }
      : null;

// «Catálogo»: a synthetic catalogue (films and series with several versions)
// filtered and paged like the coordinator does.
function catalogMock(cmd: string, a: Record<string, unknown>, joined: () => boolean, scenario: string | null) {
  if (!joined() || scenario === "unsupported") return null;
  if (scenario === "offline") throw "coordinator error: HTTP 503";
  const titles = mockCatalog();
  const wait = <T,>(value: T, ms = 250) => new Promise<T>((resolve) => setTimeout(() => resolve(value), ms));
  switch (cmd) {
    case "catalog_facets": {
      const versions = titles.flatMap((t) => t.versions);
      const count = (values: (string | null | undefined)[]) => {
        const m = new Map<string, number>();
        for (const v of values) if (v) m.set(v, (m.get(v) ?? 0) + 1);
        return [...m].map(([value, count]): CatalogFacetValue => ({ value, count })).sort((x, y) => y.count - x.count);
      };
      const langs = (lists: (string | null)[]) => count(lists.flatMap((l) => (l ?? "").split(",").map((x) => x.trim()).filter(Boolean)));
      const genres = count(titles.flatMap((t) => t.genres)).map((g) => ({ id: GENRES.indexOf(g.value) + 1, name: g.value, count: g.count }));
      return wait({
        resolutions: count(versions.map((v) => v.resolution)),
        sources: count(versions.map((v) => v.quality_extra)),
        hdr: [...count(versions.map((v) => v.hdr)), { value: "SDR", count: versions.filter((v) => !v.hdr).length }],
        video_codecs: count(versions.map((v) => v.video)),
        audio_languages: langs(versions.map((v) => v.audio)),
        subtitle_languages: langs(versions.map((v) => v.subtitles)),
        genres, year_min: 1979, year_max: 2025, versions: versions.length, titles: titles.length,
        complete: scenario !== "indexing",
      });
    }
    case "catalog_browse": {
      const r = (a.request ?? {}) as CatalogBrowseRequest;
      const has = (list: string | null, want: string) => (list ?? "").split(",").map((x) => x.trim()).includes(want);
      const passes = (v: CatalogBrowseVersion) =>
        (!r.resolutions?.length || r.resolutions.includes(v.resolution ?? ""))
        && (!r.sources?.length || r.sources.includes(v.quality_extra ?? ""))
        && (!r.hdr?.length || r.hdr.includes(v.hdr ?? "SDR"))
        && (!r.video_codecs?.length || r.video_codecs.includes(v.video ?? ""))
        && (r.audio_languages ?? []).every((l) => has(v.audio, l))
        && (r.subtitle_languages ?? []).every((l) => has(v.subtitles, l))
        && (r.size_min == null || v.size_bytes >= r.size_min) && (r.size_max == null || v.size_bytes <= r.size_max)
        && (!r.mine || v.mine)
        && (r.review == null || (r.review === "visible" ? v.publication.visible_in_api : r.review === "pending" ? !v.publication.visible_in_api && !v.publication.unavailable
          : r.review === "verified" ? v.publication.verified : v.publication.unavailable));
      const search = (r.search ?? "").trim().toLowerCase();
      let found = titles
        .filter((t) => !r.kind || t.kind === r.kind)
        .filter((t) => !search || (t.title ?? "").toLowerCase().includes(search) || String(t.tmdb_id) === search)
        .filter((t) => !r.genres?.length || t.genres.some((g) => r.genres!.includes(GENRES.indexOf(g) + 1)))
        .filter((t) => (r.year_min == null || (t.year ?? 0) >= r.year_min) && (r.year_max == null || (t.year ?? 9999) <= r.year_max))
        .filter((t) => r.versions == null || (r.versions === "single" ? t.version_count === 1 : t.version_count > 1))
        .map((t) => {
          const marked = t.versions.map((v) => ({ ...v, matches: passes(v) }));
          return { ...t, matching_count: marked.filter((v) => v.matches).length, versions: [...marked].sort((x, y) => Number(y.matches) - Number(x.matches) || y.published_at - x.published_at) };
        })
        .filter((t) => t.matching_count > 0);
      const newest = (t: CatalogTitle) => Math.max(...t.versions.map((v) => v.published_at));
      const size = (t: CatalogTitle) => Math.max(...t.versions.map((v) => v.size_bytes));
      const sort = r.sort ?? "newest";
      found = found.sort((x, y) =>
        sort === "oldest" ? newest(x) - newest(y) : sort === "largest" ? size(y) - size(x) : sort === "smallest" ? size(x) - size(y)
          : sort === "title" ? (x.title ?? "").localeCompare(y.title ?? "") : sort === "year" ? (y.year ?? 0) - (x.year ?? 0)
          : sort === "versions" ? y.version_count - x.version_count : newest(y) - newest(x));
      const pageSize = Math.min(r.page_size || 50, 50);
      const page = r.page ?? 0;
      const slice = found.slice(page * pageSize, (page + 1) * pageSize).map((t) => ({ ...t, versions: t.versions.slice(0, 12) }));
      return wait({ titles: slice, total: found.length, has_more: (page + 1) * pageSize < found.length }, 400);
    }
    case "catalog_title_versions": {
      const r = a.request as { tmdb_id: number | null; season?: number | null; offset?: number };
      const t = titles.find((x) => x.tmdb_id === r.tmdb_id);
      const versions = (t?.versions ?? []).filter((v) => r.season == null || v.season === r.season).slice(r.offset ?? 0);
      return wait({ versions: versions.map((v) => ({ ...v, matches: true })), has_more: false });
    }
    case "catalog_preview": {
      const token = String(a.preview);
      if (token.endsWith("expired")) throw "preview_expired";
      return wait({ player: token.includes("dune") ? "default" : "vlc", url: `http://127.0.0.1:53127/preview/${"7f".repeat(32)}/${token}.mkv` }, 1200);
    }
    case "catalog_download_nzb": {
      const token = String(a.preview);
      const version = titles.flatMap((title) => title.versions).find((v) => v.preview === token);
      if (!version || scenario === "download-expired") throw "preview_expired";
      if (version.publication.unavailable) throw "preview_unavailable";
      const nzb_xml = `<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
  <file poster="mock" date="1700000000" subject="${token}.mkv">
    <groups><group>alt.binaries.mock</group></groups>
    <segments><segment bytes="1" number="1">mock-${token}@example.invalid</segment></segments>
  </file>
</nzb>`;
      return wait({ name: `${token}.nzb`, nzb_xml }, 500);
    }
  }
  throw `catalog mock: unknown command ${cmd}`;
}

const GENRES = ["Acción", "Aventura", "Animación", "Comedia", "Crimen", "Documental", "Drama", "Familia", "Fantasía", "Terror", "Ciencia ficción", "Suspense"];

let catalogCache: CatalogTitle[] | null = null;
function mockCatalog(): CatalogTitle[] {
  if (catalogCache) return catalogCache;
  const now = Math.floor(Date.now() / 1000);
  const names = ["Dune: Parte dos", "Alien, el octavo pasajero", "Blade Runner", "Cosmos", "La casa de papel", "El señor de los anillos", "Interstellar", "Breaking Bad",
    "Arrival", "Dark", "Mad Max: Furia en la carretera", "Chernobyl", "Parásitos", "The Office", "Matrix", "Stranger Things", "Coco", "Los Soprano",
    "Oppenheimer", "Fargo", "Amélie", "Better Call Saul", "Gladiator", "Shōgun"];
  const qualities: [string, string | null, string | null, string, number][] = [
    ["2160p", "Remux", "DV HDR10", "h265", 58e9], ["2160p", "WEB-DL", "HDR10+", "h265", 18e9], ["1080p", "BluRay", null, "h264", 12e9],
    ["1080p", "WEB-DL", null, "h264", 6.5e9], ["720p", "WEB", null, "h264", 2.4e9], ["1080p", "WEB-DL", null, "h265", 3.1e9]];
  const audios = ["spa,eng", "spa", "eng", "spa,eng,cat", "lat,eng", "jpn,spa"];
  const out: CatalogTitle[] = [];
  for (let i = 0; i < 120; i++) {
    const base = names[i % names.length];
    const tv = /Cosmos|casa|Breaking|Dark|Chernobyl|Office|Stranger|Soprano|Fargo|Saul|Shōgun/.test(base);
    const title = i < names.length ? base : `${base} ${Math.floor(i / names.length) + 1}`;
    const n = 1 + ((i * 7) % (tv ? 9 : 4));
    const versions: CatalogBrowseVersion[] = Array.from({ length: n }, (_, j) => {
      const [resolution, source, hdr, video, size] = qualities[(i + j * 3) % qualities.length];
      const verified = (i + j) % 5 !== 0;
      return {
        title, year: 1979 + (i * 3) % 47, season: tv ? 1 + Math.floor(j / 4) : null, episodes: tv ? [1 + (j % 4)] : [],
        resolution, quality: [resolution, source].filter(Boolean).join(" "), quality_extra: source, edition: i % 11 === 0 && !tv ? "IMAX" : null, hdr, video,
        audio: audios[(i + j) % audios.length], audio_codecs: hdr ? "TrueHD, EAC3" : "EAC3", audio_channels: hdr ? "7.1" : "5.1", subtitles: j % 2 ? "spa,eng" : "spa",
        media_info: { width: resolution === "2160p" ? 3840 : resolution === "1080p" ? 1920 : 1280, height: resolution === "2160p" ? 2160 : resolution === "1080p" ? 1080 : 720, duration_secs: tv ? 2700 : 8400, container_ext: "mkv",
          audio: audios[(i + j) % audios.length].split(",").map((language) => ({ codec: hdr ? "TrueHD" : "EAC3", channels: hdr ? 8 : 6, language })), subtitles: [{ language: "spa", forced: j === 0 }] },
        size_bytes: tv ? size / 8 : size, published_at: now - (i * 37 + j * 5) * 3600,
        publication: { visible_in_api: verified, verified, identification_confirmed: (i + j) % 7 !== 0, unavailable: false },
        preview: `${i === 0 ? "dune" : "v"}-${i}-${j}`, mine: (i + j) % 6 === 0, matches: true, files: tv && j % 4 === 3 ? 2 : 1,
      };
    });
    out.push({
      kind: tv ? "tv" : "movie", tmdb_id: 1000 + i, tvdb_id: null, title, year: versions[0].year,
      poster_path: null, genres: [GENRES[i % GENRES.length], GENRES[(i * 5 + 3) % GENRES.length]].filter((g, k, all) => all.indexOf(g) === k),
      version_count: n, matching_count: n, versions,
    });
  }
  catalogCache = out;
  return out;
}
