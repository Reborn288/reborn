// The one screen: what the app is doing, one main button, and the network.
import { ArrowDown, ArrowUp, Clock3, KeyRound, Pause, Play, Plug, Power, RotateCw, ShieldCheck, Timer, UserX, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Community from "../components/Community";
import TurboCard from "../components/TurboCard";
import { Button, Card, Notice } from "../components/ui";
import { explainStatus, type FixTarget } from "../lib/errors";
import { formatBytes, formatSpeed, ipc, isWeb, openExternal, roleUploads, uploads, type AfterAction, type Overview, type ScheduledStop } from "../lib/ipc";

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

export default function Dashboard({ ov, onSettings, onChanged }: { ov: Overview; onSettings: (focus?: FixTarget) => void; onChanged?: () => void }) {
  const { t } = useTranslation();
  const speed = useSpeeds(ov);
  const perAccount = useAccountSpeeds(ov);
  const state = stateOf(ov, speed.up);
  const [busy, setBusy] = useState(false);
  const [updating, setUpdating] = useState(false);
  // «Subir» uploads in progress that must be paused before «Colaborar» works.
  const [otherActive, setOtherActive] = useState<string[] | null>(null);
  const canPoweroff = ov.can_poweroff ?? !isWeb();
  const afterCurrent = ov.after_current ?? null;
  const scheduledStop = ov.scheduled_stop ?? null;
  const [popOpen, setPopOpen] = useState(false);
  const popRef = useRef<HTMLDivElement>(null);
  const [schedWhen, setSchedWhen] = useState<"end" | "time">("end");
  const [schedAction, setSchedAction] = useState<AfterAction>("pause");
  const [schedTime, setSchedTime] = useState("02:00");
  const [schedFinish, setSchedFinish] = useState(true);
  const [schedUseDeadline, setSchedUseDeadline] = useState(false);
  const [schedDeadline, setSchedDeadline] = useState("02:30");
  const upHistory = useHistory(speed.up, ov.bytes_up_total);
  const downHistory = useHistory(speed.down, ov.bytes_down_total);
  const why = useWhy(ov);

  useEffect(() => {
    if (!popOpen) return;
    const onDown = (e: MouseEvent) => {
      if (popRef.current && !popRef.current.contains(e.target as Node)) setPopOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setPopOpen(false); };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [popOpen]);

  function nextUnixForHHMM(hhmm: string, minUnix?: number): number {
    const [h, m] = hhmm.split(":").map(Number);
    const base = minUnix ? new Date(minUnix * 1000) : new Date();
    const d = new Date(base);
    d.setHours(h || 0, m || 0, 0, 0);
    if (d.getTime() <= base.getTime()) d.setDate(d.getDate() + 1);
    return Math.floor(d.getTime() / 1000);
  }
  function fmtUnixTime(ts: number): string {
    return new Date(ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }
  async function applySchedule() {
    const action: AfterAction = canPoweroff ? schedAction : "pause";
    if (schedWhen === "end") {
      await ipc.setScheduledStop(null);
      await ipc.setAfterCurrent(action);
    } else {
      await ipc.setAfterCurrent(null);
      const at = nextUnixForHHMM(schedTime);
      const mode: ScheduledStop["mode"] = !schedFinish
        ? { kind: "exact" }
        : schedUseDeadline
          ? { kind: "window", deadline_at: nextUnixForHHMM(schedDeadline, at) }
          : { kind: "finish_current" };
      await ipc.setScheduledStop({ action, at, mode });
    }
    setPopOpen(false);
    onChanged?.();
  }
  async function clearSchedule() {
    setPopOpen(false);
    await ipc.setAfterCurrent(null);
    await ipc.setScheduledStop(null);
    onChanged?.();
  }
  const effectiveSchedAction: AfterAction = canPoweroff ? schedAction : "pause";
  const previewKey = schedWhen === "end"
    ? (effectiveSchedAction === "poweroff" ? "previewAfterPoweroff" : "previewAfterPause")
    : effectiveSchedAction === "poweroff"
      ? (!schedFinish ? "previewPoweroffExact" : schedUseDeadline ? "previewPoweroffWindow" : "previewPoweroffFinish")
      : (!schedFinish ? "previewPauseExact" : schedUseDeadline ? "previewPauseWindow" : "previewPauseFinish");
  const activePlanAction: AfterAction | null = scheduledStop?.action ?? afterCurrent;
  const activePillLabel = scheduledStop
    ? t(scheduledStop.action === "poweroff" ? "dash.after.pillAtPoweroff" : "dash.after.pillAtPause", { time: fmtUnixTime(scheduledStop.at) })
    : afterCurrent
      ? t(afterCurrent === "poweroff" ? "dash.after.pillAfterPoweroff" : "dash.after.pillAfterPause")
      : null;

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
  const problem = ov.account_suspended || latest?.key === "alldebridSuspended" ? null : latest;

  const resting = state === "resting" && (ov.availability.state === "outside_schedule" || ov.availability.state === "quota_reached");
  const stateName = resting ? t(`dash.title.${ov.availability.state as "outside_schedule"}`) : t(`dash.states.${state}`);
  const showJob = !!job && job.total_bytes > 0;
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
                onClick={() => void openExternal(ov.update_status?.release_url ?? "https://github.com/Reborn288/reborn/releases/latest")}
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
              <Button variant="secondary" className="h-8 shrink-0 px-3 text-xs" onClick={() => void openExternal("https://github.com/Reborn288/reborn/releases/latest")}>
                {t("dash.download")}
              </Button>
            )
          }
        >
          {t("dash.update", { v: ov.update_available })}
        </Notice>
      )}

      {ov.account_suspended ? (
        <div role="alert" className="overflow-hidden rounded-2xl border border-red-300 bg-card shadow-card dark:border-red-900/70">
          <div className="flex flex-col gap-5 p-6 sm:flex-row sm:items-center">
            <div className="flex h-16 w-16 shrink-0 items-center justify-center rounded-2xl bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300">
              <UserX size={28} strokeWidth={2.2} />
            </div>
            <div className="min-w-0 flex-1">
              <h1 className="text-2xl font-semibold tracking-tight">{t("dash.suspended.title")}</h1>
              <p className="mt-0.5 text-sm text-muted">{t("dash.suspended.text")}</p>
            </div>
            <Button onClick={() => onSettings("alldebrid")} icon={<KeyRound size={16} />} className="h-11 min-w-32 px-5">
              {t("dash.suspended.change")}
            </Button>
          </div>
          <p className="border-t border-line bg-field/50 px-6 py-2.5 text-xs text-muted">{t("dash.suspended.footer")}</p>
        </div>
      ) : (
      <Card className="p-0!">
        <div className="px-6 py-5">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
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
              {(LIVE.includes(state) || state === "resting" || !!activePillLabel) && (
                <div className="relative" ref={popRef}>
                  {activePillLabel ? (
                    <div
                      className={`inline-flex h-11 items-center rounded-xl border text-xs font-medium ${
                        activePlanAction === "poweroff"
                          ? "border-red-300 bg-red-50 text-red-700 dark:border-red-900/60 dark:bg-red-950/40 dark:text-red-300"
                          : "border-amber-300 bg-amber-50 text-amber-800 dark:border-amber-900/60 dark:bg-amber-950/40 dark:text-amber-300"
                      }`}
                    >
                      <button
                        type="button"
                        aria-haspopup="dialog"
                        aria-expanded={popOpen}
                        onClick={() => setPopOpen((o) => !o)}
                        className="inline-flex h-full items-center gap-1.5 pl-3 pr-2 hover:opacity-80"
                      >
                        {activePlanAction === "poweroff" ? <Power size={14} className="shrink-0" /> : <Timer size={14} className="shrink-0" />}
                        <span className="tabular-nums">{activePillLabel}</span>
                      </button>
                      <button
                        type="button"
                        aria-label={t("common.cancel")}
                        onClick={() => void clearSchedule()}
                        className="inline-flex h-full items-center border-l border-current/20 px-2 hover:opacity-80"
                      >
                        <X size={13} />
                      </button>
                    </div>
                  ) : (
                    <Button
                      variant="ghost"
                      className="h-11 border border-line px-3.5 text-sm font-medium text-muted hover:text-ink"
                      icon={<Timer size={16} />}
                      aria-haspopup="dialog"
                      aria-expanded={popOpen}
                      onClick={() => setPopOpen((o) => !o)}
                    >
                      {t("dash.after.trigger")}
                    </Button>
                  )}

                  {popOpen && (
                    <div
                      role="dialog"
                      aria-label={t("dash.after.trigger")}
                      className="absolute right-0 z-30 mt-2 w-80 space-y-3 rounded-2xl border border-line bg-card p-3.5 shadow-xl"
                    >
                      <div className="grid grid-cols-2 gap-1 rounded-xl border border-line bg-field p-0.5" role="tablist">
                        <button
                          type="button"
                          role="tab"
                          aria-selected={schedWhen === "end"}
                          onClick={() => setSchedWhen("end")}
                          className={`h-8 rounded-lg px-2 text-xs font-medium transition-colors ${
                            schedWhen === "end" ? "bg-card text-ink shadow-xs" : "text-muted hover:text-ink"
                          }`}
                        >
                          {t("dash.after.whenEnd")}
                        </button>
                        <button
                          type="button"
                          role="tab"
                          aria-selected={schedWhen === "time"}
                          onClick={() => setSchedWhen("time")}
                          className={`h-8 rounded-lg px-2 text-xs font-medium transition-colors ${
                            schedWhen === "time" ? "bg-card text-ink shadow-xs" : "text-muted hover:text-ink"
                          }`}
                        >
                          {t("dash.after.whenTime")}
                        </button>
                      </div>

                      {canPoweroff && (
                        <div className="grid grid-cols-2 gap-1 rounded-xl border border-line bg-field p-0.5" role="group" aria-label={t("dash.after.actionLabel")}>
                          <button
                            type="button"
                            onClick={() => setSchedAction("pause")}
                            className={`inline-flex h-8 items-center justify-center gap-1.5 rounded-lg text-xs font-medium transition-colors ${
                              schedAction === "pause" ? "bg-card text-ink shadow-xs" : "text-muted hover:text-ink"
                            }`}
                          >
                            <Pause size={13} className="shrink-0" />
                            {t("dash.after.actionPause")}
                          </button>
                          <button
                            type="button"
                            onClick={() => setSchedAction("poweroff")}
                            className={`inline-flex h-8 items-center justify-center gap-1.5 rounded-lg text-xs font-medium transition-colors ${
                              schedAction === "poweroff" ? "bg-red-600 text-white shadow-xs" : "text-muted hover:text-ink"
                            }`}
                          >
                            <Power size={13} className="shrink-0" />
                            {t("dash.after.actionPoweroff")}
                          </button>
                        </div>
                      )}

                      {schedWhen === "time" && (
                        <div className="space-y-2.5">
                          <div className="flex items-center gap-2">
                            <span className="text-xs font-medium text-muted">{t("dash.after.timeLabel")}</span>
                            <input
                              type="time"
                              aria-label={t("dash.after.timeLabel")}
                              value={schedTime}
                              onChange={(e) => setSchedTime(e.target.value)}
                              className="h-9 flex-1 rounded-xl border border-line bg-field px-3 text-sm font-medium tabular-nums text-ink focus:border-violet-500 focus:bg-card focus:outline-none"
                            />
                          </div>

                          <div className="grid grid-cols-2 gap-1 rounded-xl border border-line bg-field p-0.5" role="group" aria-label={t("dash.after.modeLabel")}>
                            <button
                              type="button"
                              onClick={() => setSchedFinish(true)}
                              className={`h-8 rounded-lg px-2 text-xs font-medium transition-colors ${
                                schedFinish ? "bg-card text-ink shadow-xs" : "text-muted hover:text-ink"
                              }`}
                            >
                              {t("dash.after.modeFinish")}
                            </button>
                            <button
                              type="button"
                              onClick={() => setSchedFinish(false)}
                              className={`h-8 rounded-lg px-2 text-xs font-medium transition-colors ${
                                !schedFinish ? "bg-card text-ink shadow-xs" : "text-muted hover:text-ink"
                              }`}
                            >
                              {t("dash.after.modeExact")}
                            </button>
                          </div>

                          {schedFinish && (
                            <div className="flex items-center justify-between gap-2">
                              <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-muted hover:text-ink">
                                <input
                                  type="checkbox"
                                  checked={schedUseDeadline}
                                  onChange={(e) => setSchedUseDeadline(e.target.checked)}
                                  className="h-3.5 w-3.5 rounded border-line accent-violet-600"
                                />
                                {t("dash.after.hasDeadline")}
                              </label>
                              {schedUseDeadline && (
                                <input
                                  type="time"
                                  aria-label={t("dash.after.deadlineLabel")}
                                  value={schedDeadline}
                                  onChange={(e) => setSchedDeadline(e.target.value)}
                                  className="h-8 w-28 rounded-lg border border-line bg-field px-2 text-xs font-medium tabular-nums text-ink focus:border-violet-500 focus:bg-card focus:outline-none"
                                />
                              )}
                            </div>
                          )}
                        </div>
                      )}

                      <div className="space-y-2.5 border-t border-line pt-2.5">
                        <p className="text-xs leading-relaxed text-muted">
                          {t(`dash.after.${previewKey}`, { time: schedTime, deadline: schedDeadline })}
                        </p>
                        <div className="flex justify-end gap-2">
                          {activePillLabel && (
                            <Button variant="ghost" className="h-8 px-2.5 text-xs" onClick={() => void clearSchedule()}>
                              {t("common.cancel")}
                            </Button>
                          )}
                          <Button
                            variant={effectiveSchedAction === "poweroff" ? "danger" : "primary"}
                            className="h-8 px-3.5 text-xs"
                            onClick={() => void applySchedule()}
                          >
                            {t("dash.after.apply")}
                          </Button>
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
          {showJob && (
            <div className="mt-4 h-3 overflow-hidden rounded-full bg-field">
              <div className="h-full rounded-full bg-gradient-to-r from-orange-500 to-violet-500 transition-[width] duration-700" style={{ width: `${Math.min(100, jobFraction * 100)}%` }} />
            </div>
          )}
          <div className="mt-2.5 flex flex-wrap items-baseline justify-between gap-2 text-xs text-muted">
            <span className="tabular-nums">{showJob && t(recheck ? "dash.recovered" : "dash.of", { done: formatBytes(jobDone), total: formatBytes(jobTotal) })}</span>
            <span>{(state === "resting" || state === "capped") && why ? why : t(`dash.stateText.${state}`)}</span>
          </div>
        </div>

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
        <Stat icon={<Clock3 size={16} />} tint="bg-emerald-500/25 text-emerald-300" label={t("dash.today")} value={formatBytes(ov.usage.uploaded_today)}>
        </Stat>
        <Stat icon={<Plug size={16} />} tint="bg-purple-500/25 text-purple-300" label={t("dash.conns")} value={`${ov.connections_open}`} sub={t("dash.connsOf", { max: ov.connections_max })}>
          <div className="mt-3 h-2 overflow-hidden rounded-full bg-field"><div className="h-full rounded-full bg-purple-400" style={{ width: `${ov.connections_max ? Math.min(100, (ov.connections_open / ov.connections_max) * 100) : 0}%` }} /></div>
        </Stat>
      </div>

      {/* a suspended account stops the link checks too */}
      {!ov.account_suspended && <CheckerStatus ov={ov} onSettings={() => onSettings("checker")} />}

      <Community />
    </div>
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
