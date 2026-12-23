// Pausing or shutting down later: once an upload ends («Inicio» and «Subir»)
// or at a day and time. What is under way, and how to cancel it, shows on
// every page.
import { ArrowUp, CalendarClock, CircleCheck, Monitor, Pause, Power, TriangleAlert } from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ipc, type AfterAction, type AfterPlan, type AfterScope, type Overview, type ScheduledStop } from "../lib/ipc";
import { Button, Notice, Switch } from "./ui";

type Refresh = () => unknown;

const TONE = {
  go: "border-emerald-500/60 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
  pause: "border-amber-500/60 bg-amber-500/15 text-amber-700 dark:text-amber-300",
  poweroff: "border-red-500/60 bg-red-500/15 text-red-700 dark:text-red-300",
};
const OFF = "border-line text-muted hover:bg-field hover:text-ink";

/** Runs a change and keeps its error, so a button never fails in silence. */
function useAction(onChanged?: Refresh) {
  const { t } = useTranslation();
  const [error, setError] = useState<string | null>(null);
  async function run(action: () => Promise<unknown>) {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(String(e) === "nothing_uploading" ? t("stop.nothingUploading") : t("stop.failed", { error: String(e) }));
    }
    await onChanged?.();
  }
  return { run, error };
}

function ErrorLine({ text }: { text: string | null }) {
  return text ? <p role="alert" className="flex items-start gap-2 text-sm text-red-700 dark:text-red-300"><TriangleAlert size={16} className="mt-0.5 shrink-0" />{text}</p> : null;
}

interface Choice { value: AfterAction | null; label: string; icon: typeof Power; tone: keyof typeof TONE }

/** One choice out of two or three, all in sight. */
function Choices({ label, value, choices, onPick }: { label: string; value: AfterAction | null; choices: Choice[]; onPick: (v: AfterAction | null) => void }) {
  return (
    <div role="radiogroup" aria-label={label} className="grid auto-cols-fr grid-flow-col gap-2.5">
      {choices.map((c) => (
        <button
          key={c.label}
          type="button"
          role="radio"
          aria-checked={value === c.value}
          onClick={() => value !== c.value && onPick(c.value)}
          className={"flex min-h-11 flex-col items-center justify-center gap-1 rounded-xl border px-2 py-2 text-xs font-medium transition-colors sm:flex-row sm:gap-2 sm:px-4 sm:text-sm " + (value === c.value ? TONE[c.tone] : OFF)}
        >
          <c.icon size={16} className="shrink-0" />
          {c.label}
        </button>
      ))}
    </div>
  );
}

/** «Cuando termine esta subida», for the upload of «Colaborar». */
export function AfterCurrent({ ov, canPoweroff, onChanged }: { ov: Overview; canPoweroff: boolean; onChanged?: Refresh }) {
  const { t } = useTranslation();
  const { run, error } = useAction(onChanged);
  return (
    <div className="space-y-3 border-t border-line px-6 py-4">
      <p className="text-sm font-medium">{t("stop.whenThisEnds")}</p>
      <Choices
        label={t("stop.whenThisEnds")}
        value={ov.after_current ?? null}
        choices={[
          { value: null, label: t("stop.keepGoing"), icon: ArrowUp, tone: "go" },
          { value: "pause", label: t("stop.pause"), icon: Pause, tone: "pause" },
          ...(canPoweroff ? [{ value: "poweroff", label: t("stop.poweroff"), icon: Power, tone: "poweroff" } as Choice] : []),
        ]}
        onPick={(action) => void run(async () => {
          // the end of this upload and a time are two ways to say the same
          if (action) await ipc.setScheduledStop(null);
          await ipc.setAfterCurrent(action);
        })}
      />
      <ErrorLine text={error} />
    </div>
  );
}

/** The same for «Subir»: `active` uploads are queued or running. */
export function AfterUploads({ plan, active, canPoweroff, onChanged }: { plan: AfterPlan | null; active: number; canPoweroff: boolean; onChanged?: Refresh }) {
  const { t } = useTranslation();
  const { run, error } = useAction(onChanged);
  const [picked, setPicked] = useState<AfterScope>("queue");
  const several = active > 1;
  // After the last one there is nothing left to pause.
  const scope: AfterScope = !several ? "queue" : !canPoweroff ? "current" : plan?.scope ?? picked;
  if (!active || (!several && !canPoweroff)) return null;
  const label = several && scope === "current" ? t("stop.whenCurrentEnds") : several ? t("stop.whenQueueEnds") : t("stop.whenThisEnds");
  const set = (next: AfterPlan | null) => run(() => ipc.setUploadAfter(next));
  function changeScope(next: AfterScope) {
    setPicked(next);
    if (plan) void set(next === "queue" && plan.action === "pause" ? null : { ...plan, scope: next });
  }
  const poweroff: Choice[] = canPoweroff ? [{ value: "poweroff", label: t("stop.poweroff"), icon: Power, tone: "poweroff" }] : [];
  return (
    <div className="space-y-3 rounded-xl border border-line bg-field/40 p-3.5">
      <div className="flex min-h-8 flex-wrap items-center justify-between gap-2">
        <p className="text-sm font-medium">{label}</p>
        {several && canPoweroff && (
          <div role="group" aria-label={t("stop.scope")} className="grid grid-cols-2 gap-1 rounded-xl border border-line bg-field p-1">
            {(["queue", "current"] as AfterScope[]).map((s) => (
              <button key={s} type="button" aria-pressed={scope === s} onClick={() => changeScope(s)} className={"h-7 rounded-lg px-3 text-xs font-semibold transition-colors " + (scope === s ? "bg-violet-500/25 text-ink" : "text-muted hover:text-ink")}>
                {s === "queue" ? t("stop.scopeQueue", { n: active }) : t("stop.scopeCurrent")}
              </button>
            ))}
          </div>
        )}
      </div>
      <Choices
        label={label}
        value={plan?.action ?? null}
        choices={scope === "current"
          ? [{ value: null, label: t("stop.goOnWithRest"), icon: ArrowUp, tone: "go" }, { value: "pause", label: t("stop.pauseRest"), icon: Pause, tone: "pause" }, ...poweroff]
          : [{ value: null, label: t("stop.stayOn"), icon: Monitor, tone: "go" }, ...poweroff]}
        onPick={(action) => void set(action && { action, scope })}
      />
      <ErrorLine text={error} />
    </div>
  );
}

type Draft = { day: string; time: string; action: AfterAction; finish: boolean };
/** Days offered to schedule the stop, counting today. */
const DAYS_AHEAD = 31;

const pad = (n: number) => String(n).padStart(2, "0");
const dayKey = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const clock = (d: Date) => `${pad(d.getHours())}:${pad(d.getMinutes())}`;
function dayFromToday(n: number) {
  const d = new Date();
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);
}
/** The chosen moment, or null while the time is incomplete. */
function momentOf({ day, time }: Draft): Date | null {
  if (!time) return null;
  const [y, mo, d] = day.split("-").map(Number);
  const [h, mi] = time.split(":").map(Number);
  return new Date(y, mo - 1, d, h, mi);
}
const longDay = (d: Date, language: string) =>
  d.toLocaleDateString(language, { weekday: "long", day: "numeric", month: "long" }).replace(language.startsWith("es") ? "," : "", "");

/** «Programar la parada»: applied as soon as anything changes. */
export function ScheduleStop({ plan, canPoweroff, onChanged }: { plan: ScheduledStop | null; canPoweroff: boolean; onChanged?: Refresh }) {
  const { t, i18n } = useTranslation();
  const { run, error } = useAction(onChanged);
  const finishId = useId();
  // What is being edited; without it, the row shows the plan in force.
  const [draft, setDraft] = useState<Draft | null>(null);
  const edits = useRef(0);
  const at = plan && new Date(plan.at * 1000);
  const shown: Draft | null = draft ?? (plan && at ? { day: dayKey(at), time: clock(at), action: plan.action, finish: plan.mode.kind !== "exact" } : null);
  const moment = shown && momentOf(shown);
  const past = !!moment && moment.getTime() <= Date.now();

  async function apply(next: Draft) {
    const edit = ++edits.current;
    setDraft(next);
    const when = momentOf(next);
    if (!when || when.getTime() <= Date.now()) {
      await run(() => ipc.setScheduledStop(null));
      return; // the draft stays, with its warning: nothing is scheduled
    }
    await run(async () => {
      await ipc.setAfterCurrent(null);
      if (edit !== edits.current) return;
      await ipc.setScheduledStop({ action: next.action, at: Math.floor(when.getTime() / 1000), mode: { kind: next.finish ? "finish_current" : "exact" } });
    });
    if (edit === edits.current) setDraft(null);
  }
  function toggle(on: boolean) {
    if (on) {
      const d = new Date();
      d.setHours(d.getHours() + 2, 0, 0, 0);
      return apply({ day: dayKey(d), time: clock(d), action: "pause", finish: true });
    }
    edits.current++;
    setDraft(null);
    return run(() => ipc.setScheduledStop(null));
  }
  const near = (key: string) => (key === dayKey(dayFromToday(0)) ? t("stop.today") : key === dayKey(dayFromToday(1)) ? t("stop.tomorrow") : null);
  const field = "h-11 w-full min-w-0 rounded-xl border border-line bg-field px-3 text-sm font-medium tabular-nums text-ink focus:border-violet-500 focus:outline-none";
  const chip = (active: boolean, tone: keyof typeof TONE) => "inline-flex h-11 items-center justify-center gap-2 rounded-xl border px-3 text-sm font-medium transition-colors " + (active ? TONE[tone] : OFF);
  function confirmation(d: Date, s: Draft) {
    const nearDay = near(s.day);
    const values = { near: nearDay?.toLowerCase() ?? "", day: longDay(d, i18n.language), time: s.time };
    return s.action === "poweroff" ? t(nearDay ? "stop.poweroffNear" : "stop.poweroffOn", values) : t(nearDay ? "stop.pauseNear" : "stop.pauseOn", values);
  }
  return (
    <div className="border-t border-line px-6 py-3.5">
      <div className="flex items-center gap-3">
        <CalendarClock size={16} className="shrink-0 text-muted" />
        <span className="flex-1 text-sm font-medium">{t("stop.schedule")}</span>
        <Switch label={t("stop.schedule")} hideLabel checked={!!shown} onChange={(v) => void toggle(v)} />
      </div>
      {shown && (
        <div className="mt-3 space-y-3">
          <div className={"grid grid-cols-2 gap-2.5 " + (canPoweroff ? "lg:grid-cols-4" : "sm:grid-cols-3")}>
            <select aria-label={t("stop.day")} value={shown.day} onChange={(e) => void apply({ ...shown, day: e.target.value })} className={field}>
              {Array.from({ length: DAYS_AHEAD }, (_, n) => {
                const d = dayFromToday(n);
                const key = dayKey(d);
                return <option key={key} value={key}>{near(key) ?? d.toLocaleDateString(i18n.language, { weekday: "short", day: "numeric", month: "short" })}</option>;
              })}
            </select>
            <input type="time" aria-label={t("stop.time")} value={shown.time} onChange={(e) => void apply({ ...shown, time: e.target.value })} className={field} />
            <button type="button" aria-pressed={shown.action === "pause"} onClick={() => void apply({ ...shown, action: "pause" })} className={chip(shown.action === "pause", "pause")}>
              <Pause size={16} className="shrink-0" />{t("stop.pause")}
            </button>
            {canPoweroff && (
              <button type="button" aria-pressed={shown.action === "poweroff"} onClick={() => void apply({ ...shown, action: "poweroff" })} className={chip(shown.action === "poweroff", "poweroff")}>
                <Power size={16} className="shrink-0" />{t("stop.poweroff")}
              </button>
            )}
          </div>
          <label htmlFor={finishId} className="flex w-fit cursor-pointer items-center gap-2.5 text-sm">
            <input id={finishId} type="checkbox" checked={shown.finish} onChange={(e) => void apply({ ...shown, finish: e.target.checked })} className="h-4 w-4 shrink-0 accent-violet-600" />
            {t("stop.letItFinish")}
          </label>
          <div aria-live="polite">
            {error ? <ErrorLine text={error} /> : !moment ? (
              <p className="flex items-center gap-2 text-sm text-amber-700 dark:text-amber-300"><TriangleAlert size={16} className="shrink-0" />{t("stop.incomplete")}</p>
            ) : past ? (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-2 text-sm text-amber-700 dark:text-amber-300">
                <span className="flex items-center gap-2"><TriangleAlert size={16} className="shrink-0" />{t("stop.past", { time: shown.time })}</span>
                <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => void apply({ ...shown, day: dayKey(dayFromToday(1)) })}>{t("stop.useTomorrow", { time: shown.time })}</Button>
              </div>
            ) : (
              <p className="flex items-start gap-2 text-sm">
                <CircleCheck size={16} className="mt-0.5 shrink-0 text-emerald-500" />
                <span>
                  <b>{confirmation(moment, shown)}</b>
                  {!shown.finish && <span className="text-muted"> {t("stop.cutsShort")}</span>}
                </span>
              </p>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function useSecondsLeft(at: number | null) {
  const left = () => (at ? Math.max(0, at - Math.floor(Date.now() / 1000)) : 0);
  const [seconds, setSeconds] = useState(left);
  useEffect(() => {
    if (!at) return;
    setSeconds(left());
    const i = setInterval(() => setSeconds(left()), 1000);
    return () => clearInterval(i);
  }, [at]);
  return seconds;
}

/** The stop under way and what went wrong with one, on every page. */
export function StopBanner({ ov, onChanged }: { ov: Overview; onChanged?: Refresh }) {
  const { t, i18n } = useTranslation();
  const { run, error } = useAction(onChanged);
  const seconds = useSecondsLeft(ov.poweroff_at ?? null);
  const notice = ov.after_notice ?? null;
  if (!ov.poweroff_at && !ov.stopping && !notice && !error) return null;
  const button = "h-8 shrink-0 px-3 text-xs";
  const missedAt = notice?.kind === "missed" ? new Date(notice.at * 1000) : null;
  return (
    <div className="mx-auto w-full max-w-6xl space-y-2 px-4 pt-3 sm:px-6">
      {ov.poweroff_at ? (
        <Notice tone="bad">
          <Row icon={<Power size={15} />} text={t("stop.countdown", { s: seconds })}>
            <Button variant="secondary" className={button} onClick={() => void run(ipc.cancelPoweroff)}>{t("stop.cancelPoweroff")}</Button>
            <Button variant="danger" className={button} onClick={() => void run(ipc.poweroffNow)}>{t("stop.poweroffNow")}</Button>
          </Row>
        </Notice>
      ) : ov.stopping && (
        <Notice tone="warn">
          <Row icon={ov.stopping === "poweroff" ? <Power size={15} /> : <Pause size={15} />} text={t(ov.stopping === "poweroff" ? "stop.poweroffSoon" : "stop.pauseSoon")}>
            <Button variant="secondary" className={button} onClick={() => void run(ipc.cancelPoweroff)}>{t("common.cancel")}</Button>
          </Row>
        </Notice>
      )}
      {notice && (
        <Notice tone={notice.kind === "missed" ? "warn" : "bad"}>
          <Row
            icon={<TriangleAlert size={15} />}
            text={notice.kind === "missed" && missedAt
              ? t("stop.missed", { day: longDay(missedAt, i18n.language), time: clock(missedAt) })
              : t(notice.kind === "no_permission" ? "stop.noPermission" : "stop.poweroffFailed")}
            detail={notice.kind !== "missed" ? notice.error : undefined}
          >
            <Button variant="secondary" className={button} onClick={() => void run(ipc.dismissAfterNotice)}>{t("stop.dismiss")}</Button>
          </Row>
        </Notice>
      )}
      <ErrorLine text={error} />
    </div>
  );
}

/** A text with its buttons, which go below it on a narrow window. */
function Row({ icon, text, detail, children }: { icon: ReactNode; text: string; detail?: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2.5">
      <span className="flex min-w-48 flex-1 items-start gap-2">
        <span className="mt-0.5 shrink-0">{icon}</span>
        <span className="min-w-0">
          <b className="font-medium tabular-nums">{text}</b>
          {detail && <span className="mt-0.5 block text-xs break-words opacity-80">{detail}</span>}
        </span>
      </span>
      <span className="flex shrink-0 gap-2">{children}</span>
    </div>
  );
}
