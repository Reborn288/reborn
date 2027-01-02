// The one screen: what the app is doing, one main button, and the network.
import { ArrowDown, ArrowUp, KeyRound, PackageCheck, Pause, Play, Plug, Power, RotateCw, ShieldCheck, Timer, UserX } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Community from "../components/Community";
import { StopLine } from "../components/StopControls";
import TurboCard from "../components/TurboCard";
import { Button, Card, Notice } from "../components/ui";
import { explainStatus, type FixTarget } from "../lib/errors";
import { formatBytes, formatSpeed, ipc, isWeb, openExternal, roleUploads, uploads, type AfterAction, type CommunityOverview, type Overview } from "../lib/ipc";
import { useCommunity } from "../lib/community";
import { useSecondsLeft } from "../lib/remaining";

type State = "uploading" | "recovering" | "waiting" | "paused" | "resting" | "capped" | "stopped" | "problem";

/** Upload/download speed from the totals of consecutive polls (smoothed). */
function useSpeeds(ov: Overview) {
  const last = useRef<{ t: number; up: number; down: number } | null>(null);
  const [speed, setSpeed] = useState({ up: 0, down: 0 });
  useEffect(() => {
    const now = performance.now();
    const prev = last.current;
    last.current = { t: now, up: ov.bytes_up_total, down: ov.bytes_down_total };
    if (!prev) return;
    const dt = (now - prev.t) / 1000;
    if (dt <= 0.2) return;
    const up = Math.max(0, (ov.bytes_up_total - prev.up) / dt);
    const down = Math.max(0, (ov.bytes_down_total - prev.down) / dt);
    setSpeed((s) => ({ up: s.up * 0.4 + up * 0.6, down: s.down * 0.4 + down * 0.6 }));
  }, [ov.bytes_up_total, ov.bytes_down_total]);
  return speed;
}

/** Upload speed of each account that posts, when there is more than one. */
function useAccountSpeeds(ov: Overview) {
  const last = useRef<{ t: number; by: Record<string, number> } | null>(null);
  const [speeds, setSpeeds] = useState<Record<string, number>>({});
  const accounts = (ov.usenet_accounts ?? []).filter((a) => a.enabled !== false && roleUploads(a.role) && a.bytes_up_total !== undefined);
  const key = accounts.map((a) => `${a.name}:${a.bytes_up_total}`).join("|");
  useEffect(() => {
    const now = performance.now();
    const by = Object.fromEntries(accounts.map((a) => [a.name, a.bytes_up_total ?? 0]));
    const prev = last.current;
    last.current = { t: now, by };
    if (!prev) return;
    const dt = (now - prev.t) / 1000;
    if (dt <= 0.2) return;
    setSpeeds((s) => Object.fromEntries(Object.entries(by).map(([name, total]) => {
      const v = Math.max(0, (total - (prev.by[name] ?? total)) / dt);
      return [name, (s[name] ?? v) * 0.4 + v * 0.6];
    })));
  }, [key]);
  // labelled by provider (`news.vipernews.com` → vipernews) to fit the tile;
  // by profile name when two share a server
  const label = (a: (typeof accounts)[number]) => (accounts.filter((b) => b.host === a.host).length > 1 ? a.name : a.host.replace(/^(news|reader|nntp)\d*\./i, "").replace(/\.[a-z]+$/i, ""));
  return accounts.length > 1 ? accounts.map((a) => ({ name: a.name, label: label(a), speed: speeds[a.name] ?? 0 })) : [];
}

/** A resumed job reading again what it had already uploaded, or null. */
function recheckOf(ov: Overview) {
  const total = ov.worker_job?.recheck_total_bytes ?? 0;
  const done = ov.worker_job?.rechecked_bytes ?? 0;
  return done < total ? { done, total } : null;
}

function stateOf(ov: Overview, up: number): State {
  if (ov.worker_error && !ov.worker_running) return "problem";
  if (ov.usage.manual_pause) return "paused";
  if (!ov.worker_running) return "stopped";
  if (ov.availability.state === "upload_cap_reached") return "capped";
  if (ov.availability.state !== "available") return "resting";
  if (ov.worker_job && recheckOf(ov)) return "recovering";
  if (ov.worker_job && (ov.connections_open > 0 || up > 0)) return "uploading";
  return "waiting";
}

const LIVE: State[] = ["uploading", "recovering", "waiting"];
const DOT: Record<State, string> = {
  uploading: "bg-emerald-400", recovering: "bg-sky-400", waiting: "bg-sky-400", paused: "bg-slate-400",
  resting: "bg-indigo-300", capped: "bg-emerald-400", stopped: "bg-slate-400", problem: "bg-red-400",
};

/** The last speeds seen, for the little graph of a tile. */
function useHistory(value: number, tick: number) {
  const [list, setList] = useState<number[]>([]);
  useEffect(() => setList((l) => [...l.slice(-29), value]), [tick, value]);
  return list;
}

function Spark({ data, className }: { data: number[]; className: string }) {
  const max = Math.max(1, ...data);
  const points = data.length > 1 ? data.map((v, i) => `${(i / (data.length - 1)) * 200},${30 - (v / max) * 26}`).join(" ") : "0,30 200,30";
  return (
    <svg viewBox="0 0 200 32" preserveAspectRatio="none" className={`mt-2 h-8 w-full ${className}`} aria-hidden>
      <polygon points={`0,32 ${points} 200,32`} fill="currentColor" opacity="0.15" />
      <polyline points={points} fill="none" stroke="currentColor" strokeWidth="2" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

/** "at 09:00" today, "on Monday at 09:00" another day. */
function useWhen() {
  const { t, i18n } = useTranslation();
  return (iso: string | null | undefined) => {
    if (!iso) return "";
    const d = new Date(iso);
    const time = d.toLocaleTimeString(i18n.language, { hour: "2-digit", minute: "2-digit" });
    if (d.toDateString() === new Date().toDateString()) return t("dash.at", { time });
    return t("dash.onAt", { day: d.toLocaleDateString(i18n.language, { weekday: "long" }), time });
  };
}

/** Why the worker is not working now, when the schedule or a limit stops it. */
function useWhy(ov: Overview) {
  const { t } = useTranslation();
  const when = useWhen();
  const a = ov.availability;
  switch (a.state) {
    case "resting": return t("dash.why.resting", { t: when(a.until) });
    case "outside_schedule": return a.next_start ? t("dash.why.outside_schedule", { t: when(a.next_start) }) : t("dash.why.outside_never");
    case "quota_reached": return t("dash.why.quota_reached", { t: when(a.resets_at) });
    case "upload_cap_reached": return t("dash.why.upload_cap_reached", { size: formatBytes(a.limit) });
    default: return null;
  }
}

/** Set once the user has read that this computer also copies to 1Fichier. */
const COPIES_SEEN = "reborn.copies.seen";

export default function Dashboard({ ov, onSettings, onChanged }: { ov: Overview; onSettings: (focus?: FixTarget) => void; onChanged?: () => unknown }) {
  const { t } = useTranslation();
  const speed = useSpeeds(ov);
  const perAccount = useAccountSpeeds(ov);
  const state = stateOf(ov, speed.up);
  const [copiesSeen, setCopiesSeen] = useState(() => localStorage.getItem(COPIES_SEEN) !== null);
  const [busy, setBusy] = useState(false);
  const [updating, setUpdating] = useState(false);
  // «Subir» uploads in progress that must be paused before «Colaborar» works.
  const [otherActive, setOtherActive] = useState<string[] | null>(null);
  const canPoweroff = ov.can_poweroff ?? !isWeb();
  const upHistory = useHistory(speed.up, ov.bytes_up_total);
  const downHistory = useHistory(speed.down, ov.bytes_down_total);
  const why = useWhy(ov);

  /** Live, unpaused «Subir» uploads. */
  async function activeLocalUploads(): Promise<string[]> {
    const list = await uploads.list().catch(() => []);
    return list.filter((u) => (u.state === "queued" || u.state === "running") && !u.paused).map((u) => u.id);
  }

  async function primary(confirmed = false) {
    const resuming = state === "paused" || state === "stopped" || state === "problem";
    if (resuming && !confirmed) {
      const active = await activeLocalUploads();
      if (active.length) {
        setOtherActive(active);
        return;
      }
    }
    setBusy(true);
    try {
      if (confirmed && otherActive) {
        await Promise.all(otherActive.map((id) => uploads.pause(id, true)));
        setOtherActive(null);
      }
      if (state === "capped") {
        await ipc.resetUploadCap();
      } else if (state === "paused") {
        await ipc.setManualPause(false);
        if (!ov.worker_running) await ipc.workerStart();
      } else if (state === "stopped" || state === "problem") {
        await ipc.workerStart();
      } else {
        await ipc.setManualPause(true);
      }
    } finally {
      setBusy(false);
    }
  }
  const primaryLabel = state === "capped" ? t("dash.resetCap") : state === "paused" ? t("dash.resume") : state === "stopped" ? t("dash.start") : state === "problem" ? t("dash.retry") : t("dash.pause");
  const primaryIcon = state === "paused" || state === "stopped" || state === "capped" ? <Play size={16} /> : state === "problem" ? <RotateCw size={16} /> : <Pause size={16} />;

  const job = ov.worker_job;
  const recheck = state === "recovering" ? recheckOf(ov) : null;
  const jobDone = recheck ? recheck.done : (job?.bytes_confirmed ?? 0);
  const jobTotal = recheck ? recheck.total : (job?.total_bytes ?? 0);
  const jobFraction = jobTotal > 0 ? jobDone / jobTotal : 0;
  const latest = ov.worker_error
    ? { ...explainStatus("other", ov.worker_error), raw: ov.worker_error, retrying: false }
    : ov.status.last_error && Date.now() / 1000 - ov.status.last_error.at < 30 * 60
      ? { ...explainStatus(ov.status.last_error.kind, ov.status.last_error.message), raw: ov.status.last_error.message, retrying: ov.status.last_error.retrying }
      : null;
  // The red card says it all while suspended; once the key changes, the old
  // message about the previous one is no longer true.
  const withoutPremium = !!ov.account_not_premium && !ov.nzb_jobs;
  const problem = ov.account_suspended || latest?.key === "alldebridSuspended" || (ov.account_not_premium && latest?.key === "alldebridPremium") ? null : latest;

  const resting = state === "resting" && (ov.availability.state === "outside_schedule" || ov.availability.state === "quota_reached");
  const stateName = ov.copying && state === "uploading" ? t("dash.copying") : resting ? t(`dash.title.${ov.availability.state as "outside_schedule"}`) : t(`dash.states.${state}`);
  const showJob = !!job && job.total_bytes > 0;
  const community = useCommunity();
  // while recovering, what is measured is the check, not the upload
  const secondsLeft = useSecondsLeft(showJob && state === "uploading" && !recheck ? `${ov.current_file}:${jobTotal}` : null, jobDone, jobTotal, ov);
  const notReady = (ov.usenet_accounts ?? []).filter((a) => a.enabled !== false && a.role != null && a.role !== "checker" && !a.ready);

  return (
    <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 px-4 py-5 sm:px-6">
      {ov.update_required_version && (
        <Notice
          tone="warn"
          action={
            ov.update_status?.can_self_update ? (
              <Button
                variant="primary"
                loading={updating || ov.update_status.state === "downloading" || ov.update_status.state === "restarting"}
                className="h-8 shrink-0 px-3 text-xs"
                onClick={async () => {
                  setUpdating(true);
                  try {
                    await ipc.updateApply();
                  } catch {
                    await ipc.updateCheck().catch(() => {});
                  } finally {
                    setUpdating(false);
                  }
                }}
              >
                {t("dash.updateNow")}
              </Button>
            ) : (
              <Button
                variant="secondary"
                className="h-8 shrink-0 px-3 text-xs"
                onClick={() => void openExternal(ov.update_status?.release_url ?? "https://github.com/Nebula-Reborn/nebula-reborn-worker/releases/latest")}
              >
                {t("dash.download")}
              </Button>
            )
          }
        >
          <div>
            {t(ov.update_status?.can_self_update ? "dash.updateRequired" : "dash.updateRequiredManual", {
              v: ov.update_required_version.replace(/^v/, ""),
            })}
            {!ov.update_status?.can_self_update && ov.update_status?.cannot_update_reason && (
              <span className="mt-1 block text-xs opacity-80">{ov.update_status.cannot_update_reason}</span>
            )}
          </div>
        </Notice>
      )}

      {!ov.update_required_version && ov.update_available && !isWeb() && (
        <Notice
          tone="info"
          action={
            ov.update_status?.can_self_update &&
            (ov.update_status.state === "available" || ov.update_status.state === "ready_to_restart") ? (
              <Button
                variant="secondary"
                loading={updating}
                className="h-8 shrink-0 px-3 text-xs"
                onClick={async () => {
                  setUpdating(true);
                  try {
                    await ipc.updateApply();
                  } catch {
                    await ipc.updateCheck().catch(() => {});
                  } finally {
                    setUpdating(false);
                  }
                }}
              >
                {t("dash.updateNow")}
              </Button>
            ) : (
              <Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => void openExternal("https://github.com/Nebula-Reborn/nebula-reborn-worker/releases/latest")}>
                {t("dash.download")}
              </Button>
            )
          }
        >
          {t("dash.update", { v: ov.update_available })}
        </Notice>
      )}

      {ov.copies && !copiesSeen && (
        <Notice
          tone="info"
          action={
            <Button
              variant="secondary"
              className="h-8 shrink-0 px-3 text-xs"
              onClick={() => {
                localStorage.setItem(COPIES_SEEN, "1");
                setCopiesSeen(true);
              }}
            >
              {t("dash.copiesOk")}
            </Button>
          }
        >
          {t("dash.copiesNotice")}
        </Notice>
      )}

      {ov.account_suspended ? (
        <AccountCard title={t("dash.suspended.title")} text={t("dash.suspended.text")} footer={t("dash.suspended.footer")}>
          <Button onClick={() => onSettings("alldebrid")} icon={<KeyRound size={16} />} className="h-11 min-w-32 px-5">
            {t("dash.suspended.change")}
          </Button>
        </AccountCard>
      ) : withoutPremium ? (
        <WithoutPremium onSettings={() => onSettings("alldebrid")} onChanged={onChanged} />
      ) : (
      <Card className="overflow-hidden p-0!">
        <div className="px-6 py-5">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-48 flex-1">
              <span className={"inline-flex items-center gap-2 rounded-full px-2.5 py-1 text-[11px] font-bold uppercase tracking-wider " + (LIVE.includes(state) ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300" : "bg-field text-muted")}>
                <span className={`h-2 w-2 rounded-full ${DOT[state]} ${LIVE.includes(state) ? "pulse-dot" : ""}`} />
                {stateName}
              </span>
              <h1 className="mt-2 truncate text-2xl font-bold tracking-tight">{showJob ? ov.current_file ?? "…" : stateName}</h1>
            </div>
            <div className="flex flex-wrap items-center gap-3">
              {showJob && <div className="mr-2 text-4xl font-bold tracking-tight tabular-nums">{Math.floor(jobFraction * 100)}<span className="text-xl text-muted"> %</span></div>}
              <Button onClick={() => primary()} loading={busy} icon={primaryIcon} variant={LIVE.includes(state) || state === "resting" ? "secondary" : "primary"} className="h-11 min-w-32 px-5">
                {primaryLabel}
              </Button>
            </div>
          </div>
          {showJob && (
            <div className="mt-4 h-3 overflow-hidden rounded-full bg-field">
              <div className={"h-full rounded-full bg-emerald-500 transition-[width,opacity] duration-700 " + (state === "uploading" || state === "recovering" ? "progress-live" : "opacity-50")} style={{ width: `${Math.min(100, jobFraction * 100)}%` }} />
            </div>
          )}
          {showJob && (
            <div className="mt-3 flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 text-sm tabular-nums">
              <span className="text-muted">{t(recheck ? "dash.recovered" : "dash.of", { done: formatBytes(jobDone), total: formatBytes(jobTotal) })}</span>
              {state === "uploading" && !recheck && <TimeLeft seconds={secondsLeft} missing={Math.max(0, jobTotal - jobDone)} then={ov.after_current ?? null} />}
            </div>
          )}
          {state !== "uploading" && (
            <p className={"text-xs text-muted " + (showJob ? "mt-1.5" : "mt-2.5")}>
              {(state === "resting" || state === "capped") && why ? why : t(`dash.stateText.${state}`)}
            </p>
          )}
        </div>

        <StopLine ov={ov} uploading={!!showJob && ["available", "resting"].includes(ov.availability.state)} canPoweroff={canPoweroff} onChanged={onChanged} />

        {otherActive && (
          <div className="border-t border-line px-6 py-4">
            <Notice
              tone="warn"
              action={
                <div className="flex shrink-0 gap-2">
                  <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setOtherActive(null)}>
                    {t("common.cancel")}
                  </Button>
                  <Button className="h-8 px-3 text-xs" onClick={() => primary(true)}>
                    {t("dash.pauseUploadsYes")}
                  </Button>
                </div>
              }
            >
              {t("dash.uploadsActive", { n: otherActive.length })}
            </Notice>
          </div>
        )}
      </Card>
      )}

      {ov.account_not_premium && !ov.account_suspended && !withoutPremium && (
        <Notice tone="warn" action={<Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => onSettings("alldebrid")}>{t("dash.fix.alldebrid")}</Button>}>
          {t("dash.noPremium.nzbOnly")}
        </Notice>
      )}

      {problem && (
        <Notice
          tone={problem.retrying ? "warn" : "bad"}
          action={
            problem.fix && (
              <Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => onSettings(problem.fix)}>
                {t(`dash.fix.${problem.fix}`)}
              </Button>
            )
          }
        >
          <p className="font-medium">{t(`err.${problem.key}`)}</p>
          {problem.retrying && <p className="mt-0.5 opacity-80">{t("dash.retrying")}</p>}
          <details className="mt-1.5">
            <summary className="cursor-pointer text-xs opacity-70">{t("dash.details")}</summary>
            <p className="mt-1 break-words font-mono text-[11px] opacity-70">{problem.raw}</p>
          </details>
        </Notice>
      )}

      {notReady.map((a) => (
        <Notice key={a.name} tone="warn" action={<Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => onSettings("destination")}>{t("dash.setPassword")}</Button>}>
          {t("dash.noPassword", { host: a.host || a.name })}
        </Notice>
      ))}

      <TurboCard />

      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Stat icon={<ArrowUp size={16} />} tint="bg-orange-500/25 text-orange-300" label={t("dash.up")} value={formatSpeed(speed.up)}>
          <Spark data={upHistory} className="text-orange-400" />
          {perAccount.length > 0 && (
            <ul className="mt-1 space-y-0.5 text-[11px] leading-tight text-muted" aria-label={t("dash.upByAccount")}>
              {perAccount.map((a) => (
                <li key={a.name} className="flex justify-between gap-2">
                  <span className="truncate" title={a.name}>{a.label}</span>
                  <span className="shrink-0 tabular-nums">{formatSpeed(a.speed)}</span>
                </li>
              ))}
            </ul>
          )}
        </Stat>
        <Stat icon={<ArrowDown size={16} />} tint="bg-violet-500/25 text-violet-300" label={t("dash.down")} value={formatSpeed(speed.down)}>
          <Spark data={downHistory} className="text-violet-400" />
        </Stat>
        <Stat icon={<Plug size={16} />} tint="bg-purple-500/25 text-purple-300" label={t("dash.conns")} value={`${ov.connections_open}`} sub={t("dash.connsOf", { max: ov.connections_max })}>
          <div className="mt-3 h-2 overflow-hidden rounded-full bg-field"><div className="h-full rounded-full bg-purple-400" style={{ width: `${ov.connections_max ? Math.min(100, (ov.connections_open / ov.connections_max) * 100) : 0}%` }} /></div>
        </Stat>
        <Contribution community={community} last24h={ov.uploaded_24h ?? 0} />
      </div>

      {/* a suspended account stops the link checks too */}
      {!ov.account_suspended && <CheckerStatus ov={ov} onSettings={() => onSettings("checker")} />}

      <Community c={community} />
    </div>
  );
}

/** When the upload in progress ends, and what happens then. */
function TimeLeft({ seconds, missing, then }: { seconds: number | null; missing: number; then: AfterAction | null }) {
  const { t, i18n } = useTranslation();
  if (missing === 0) return <span className="text-muted">{t("dash.left.ending")}</span>;
  if (seconds === null) return <span className="text-muted">{t("dash.left.working")}</span>;
  const minutes = Math.max(1, Math.ceil(seconds / 60));
  const left = minutes < 60 ? t("dash.left.minutes", { m: minutes })
    : minutes < 48 * 60 ? t("dash.left.hours", { h: Math.floor(minutes / 60), m: minutes % 60 })
    : t("dash.left.days", { d: Math.round(minutes / (24 * 60)) });
  const end = new Date(Date.now() + seconds * 1000);
  const time = end.toLocaleTimeString(i18n.language, { hour: "2-digit", minute: "2-digit" })
    + (end.toDateString() === new Date().toDateString() ? "" : ` (${end.toLocaleDateString(i18n.language, { weekday: "short" })})`);
  const look = then === "poweroff" ? { tone: "text-red-700 dark:text-red-300", icon: Power, key: "dash.left.poweroffAt" as const }
    : then === "pause" ? { tone: "text-amber-700 dark:text-amber-300", icon: Pause, key: "dash.left.pauseAt" as const }
    : { tone: "text-emerald-700 dark:text-emerald-300", icon: Timer, key: "dash.left.endsAt" as const };
  return (
    <span className="flex items-center gap-2">
      <look.icon size={15} className={"shrink-0 " + look.tone} />
      <span><b className="text-ink">{left}</b><span className={look.tone}> · {t(look.key, { time })}</span></span>
    </span>
  );
}

/** What this collaborator has given: the totals come from the coordinator (all
 * their computers), the last 24 hours from this one. */
function Contribution({ community, last24h }: { community: CommunityOverview | null | undefined; last24h: number }) {
  const { t, i18n } = useTranslation();
  const me = community?.ranking.find((r) => r.you);
  const known = !!community?.enabled;
  return (
    <Stat
      icon={<PackageCheck size={16} />}
      tint="bg-emerald-500/25 text-emerald-300"
      label={t("dash.given.title")}
      value={known ? (me?.jobs_completed ?? 0).toLocaleString(i18n.language) : community === undefined ? "…" : formatBytes(last24h)}
      sub={t(known || community === undefined ? "dash.given.completed" : "dash.given.in24h")}
    >
      {known && !me && <p className="mt-2 text-[11px] leading-snug text-muted">{t("dash.given.none")}</p>}
      {me && (
        <dl className="mt-2.5 divide-y divide-line border-t border-line text-[11px] whitespace-nowrap sm:text-xs [&>div]:flex [&>div]:items-baseline [&>div]:justify-between [&>div]:gap-1 [&>div]:py-1.5 [&_dd]:font-semibold [&_dd]:tabular-nums [&_dt]:text-muted">
          <div><dt>{t("dash.given.last24h")}</dt><dd>{formatBytes(last24h)}</dd></div>
          <div className="pb-0!"><dt>{t("dash.given.total")}</dt><dd>{formatBytes(me.bytes_uploaded)}</dd></div>
        </dl>
      )}
    </Stat>
  );
}

function Stat({ icon, tint, label, value, sub, children }: { icon: React.ReactNode; tint: string; label: string; value: string; sub?: string; children?: React.ReactNode }) {
  return (
    <Card className="px-4 py-3.5">
      <div className="flex items-center gap-2.5 text-xs font-semibold text-muted">
        <span className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-xl ${tint}`}>{icon}</span>
        {label}
      </div>
      <div className="mt-2 text-2xl font-bold tabular-nums tracking-tight">
        {value}
        {sub && <span className="ml-1 text-xs font-normal text-muted">{sub}</span>}
      </div>
      {children}
    </Card>
  );
}

/** The account stops all the work: said in place of the upload card. */
function AccountCard({ title, text, footer, children }: { title: string; text: string; footer: string; children: React.ReactNode }) {
  return (
    <div role="alert" className="overflow-hidden rounded-2xl border border-red-300 bg-card shadow-card dark:border-red-900/70">
      <div className="flex flex-col gap-5 p-6 sm:flex-row sm:items-center">
        <div className="flex h-16 w-16 shrink-0 items-center justify-center rounded-2xl bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300">
          <UserX size={28} strokeWidth={2.2} />
        </div>
        <div className="min-w-0 flex-1">
          <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
          <p className="mt-0.5 text-sm text-muted">{text}</p>
        </div>
        {children}
      </div>
      <p className="border-t border-line bg-field/50 px-6 py-2.5 text-xs text-muted">{footer}</p>
    </div>
  );
}

function WithoutPremium({ onSettings, onChanged }: { onSettings: () => void; onChanged?: () => unknown }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<"still" | "failed" | null>(null);
  async function recheck() {
    setBusy(true);
    setResult(null);
    try {
      if (!(await ipc.checkAlldebrid()).premium) setResult("still");
      await onChanged?.();
    } catch {
      setResult("failed");
    } finally {
      setBusy(false);
    }
  }
  return (
    <AccountCard title={t("dash.noPremium.title")} text={t("dash.noPremium.text")} footer={t("dash.noPremium.footer")}>
      <div className="flex shrink-0 flex-col gap-2">
        <Button onClick={() => void recheck()} loading={busy} icon={<RotateCw size={16} />} className="h-11 px-5">{t("dash.noPremium.recheck")}</Button>
        <Button variant="secondary" onClick={onSettings} icon={<KeyRound size={16} />} className="h-11 px-5">{t("dash.suspended.change")}</Button>
        <span aria-live="polite" className="text-center text-xs text-red-700 empty:hidden dark:text-red-300">{result && t(`dash.noPremium.${result}`)}</span>
      </div>
    </AccountCard>
  );
}

/** Link checking is optional: a calm card that says whether it is on. */
function CheckerStatus({ ov, onSettings }: { ov: Overview; onSettings: () => void }) {
  const { t } = useTranslation();
  const account = (ov.usenet_accounts ?? []).find((a) => a.enabled !== false && (
    ov.checker_profile === undefined ? a.role === "checker" : a.name === ov.checker_profile
  ));
  const on = !!account?.ready;
  const text = on ? t("checker.onHint", { host: account.host || account.name }) : account ? t("checker.passwordText") : t("checker.offText");
  return (
    <Card className="flex flex-wrap items-center gap-3 px-4 py-3">
      <span className={"flex h-9 w-9 shrink-0 items-center justify-center rounded-xl " + (on ? "bg-emerald-500/20 text-emerald-400" : "bg-field text-muted")}><ShieldCheck size={17} /></span>
      <div className="min-w-48 flex-1" data-checker={on ? "on" : "off"}>
        <div className="flex items-center gap-2 text-sm font-semibold">
          {t(on ? "checker.on" : "checker.title")}
          {!on && <span className="text-xs font-normal text-muted">{t("checker.optional")}</span>}
        </div>
        <p className="text-xs text-muted">{text}</p>
      </div>
      <Button variant="secondary" className="h-8 px-3 text-xs" onClick={onSettings}>
        {t(on ? "checker.change" : account ? "dash.setPassword" : "checker.activate")}
      </Button>
    </Card>
  );
}
