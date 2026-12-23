// Pausing or shutting down later: once an upload ends («Inicio» and «Subir»)
// or at a day and time. What is under way, and how to cancel it, shows on
// every page.
import { ArrowUp, CalendarClock, Monitor, Pause, Power, TriangleAlert } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ipc, type AfterAction, type AfterPlan, type AfterScope, type Overview } from "../lib/ipc";
import { Button, Notice } from "./ui";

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

/** «Cuando termine…» in «Subir»: `active` uploads are queued or running. */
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

interface Segment { value: AfterAction | null; label: string; icon: typeof Power; tone: keyof typeof TONE }

/** A small choice in one piece, like the speed unit in the menu. */
function Segments({ label, value, options, onPick }: { label: string; value: AfterAction | null; options: Segment[]; onPick: (v: AfterAction | null) => void }) {
  const on = { go: "bg-emerald-500/20 text-emerald-700 dark:text-emerald-300", pause: "bg-amber-500/20 text-amber-700 dark:text-amber-300", poweroff: "bg-red-500/20 text-red-700 dark:text-red-300" };
  return (
    <div role="radiogroup" aria-label={label} className="flex w-full gap-1 rounded-xl border border-line bg-field p-1 sm:w-auto">
      {options.map((o) => (
        <button
          key={o.label}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          onClick={() => value !== o.value && onPick(o.value)}
          className={"flex h-8 flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-lg px-2 text-[13px] sm:px-3 font-medium transition-colors " + (value === o.value ? on[o.tone] : "text-muted hover:text-ink")}
        >
          <o.icon size={14} className="shrink-0 max-sm:hidden" />{o.label}
        </button>
      ))}
    </div>
  );
}

/**
 * Stopping later, always in one line: what happens when this upload ends, or
 * the day and time chosen instead (the two exclude each other).
 */
export function StopLine({ ov, uploading, canPoweroff, onChanged }: { ov: Overview; uploading: boolean; canPoweroff: boolean; onChanged?: Refresh }) {
  const { t, i18n } = useTranslation();
  const { run, error } = useAction(onChanged);
  const [draft, setDraft] = useState<Draft | null>(null);
  const plan = ov.scheduled_stop ?? null;
  const at = plan && new Date(plan.at * 1000);
  const moment = draft && momentOf(draft);
  const past = !!moment && moment.getTime() <= Date.now();
  const near = (key: string) => (key === dayKey(dayFromToday(0)) ? t("stop.today") : key === dayKey(dayFromToday(1)) ? t("stop.tomorrow") : null);
  function sentence(d: Date, action: AfterAction) {
    const day = near(dayKey(d));
    const values = { near: day?.toLowerCase() ?? "", day: longDay(d, i18n.language), time: clock(d) };
    return action === "poweroff" ? t(day ? "stop.poweroffNear" : "stop.poweroffOn", values) : t(day ? "stop.pauseNear" : "stop.pauseOn", values);
  }
  const pause: Segment = { value: "pause", label: t("stop.pause"), icon: Pause, tone: "pause" };
  const poweroff: Segment[] = canPoweroff ? [{ value: "poweroff", label: t("stop.poweroff"), icon: Power, tone: "poweroff" }] : [];

  function edit() {
    if (plan && at) return setDraft({ day: dayKey(at), time: clock(at), action: plan.action, finish: plan.mode.kind !== "exact" });
    const d = new Date();
    d.setHours(d.getHours() + 2, 0, 0, 0);
    setDraft({ day: dayKey(d), time: clock(d), action: canPoweroff ? "poweroff" : "pause", finish: true });
  }
  async function save() {
    if (!draft || !moment || past) return;
    await run(async () => {
      await ipc.setAfterCurrent(null);
      await ipc.setScheduledStop({ action: draft.action, at: Math.floor(moment.getTime() / 1000), mode: { kind: draft.finish ? "finish_current" : "exact" } });
    });
    setDraft(null);
  }
  const field = "h-10 rounded-xl border border-line bg-field px-3 text-sm font-medium tabular-nums text-ink focus:border-violet-500 focus:outline-none";
  const line = "flex min-h-[4.25rem] flex-wrap items-center gap-x-3 gap-y-2.5 border-t border-line px-6 py-3";

  if (draft) return (
    <div className="border-t border-line">
      <form className={line.replace("border-t border-line ", "")} onSubmit={(e) => { e.preventDefault(); void save(); }}>
        <CalendarClock size={17} className="shrink-0 text-muted" />
        <select aria-label={t("stop.day")} value={draft.day} onChange={(e) => setDraft({ ...draft, day: e.target.value })} className={field}>
          {Array.from({ length: DAYS_AHEAD }, (_, n) => {
            const d = dayFromToday(n);
            const key = dayKey(d);
            return <option key={key} value={key}>{near(key) ?? d.toLocaleDateString(i18n.language, { weekday: "short", day: "numeric", month: "short" })}</option>;
          })}
        </select>
        <input type="time" aria-label={t("stop.time")} value={draft.time} onChange={(e) => setDraft({ ...draft, time: e.target.value })} className={field} />
        <Segments label={t("stop.schedule")} value={draft.action} options={[pause, ...poweroff]} onPick={(a) => a && setDraft({ ...draft, action: a })} />
        <label className="flex cursor-pointer items-center gap-2 text-[13px] text-muted">
          <input type="checkbox" checked={draft.finish} onChange={(e) => setDraft({ ...draft, finish: e.target.checked })} className="h-4 w-4 shrink-0 accent-violet-600" />
          {t("stop.letItFinish")}
        </label>
        <span className="ml-auto flex gap-2 max-sm:w-full max-sm:*:flex-1">
          <Button type="button" variant="ghost" className="h-9 px-3" onClick={() => setDraft(null)}>{t("common.cancel")}</Button>
          <Button type="submit" className="h-10 px-4" disabled={!moment || past}>{t("stop.set")}</Button>
        </span>
      </form>
      {(past || !moment) && (
        <div role="status" className="flex flex-wrap items-center gap-x-3 gap-y-2 px-6 pb-3 text-[13px] text-amber-700 dark:text-amber-300">
          <span className="flex items-center gap-2"><TriangleAlert size={14} className="shrink-0" />{past ? t("stop.past", { time: draft.time }) : t("stop.incomplete")}</span>
          {past && <Button type="button" variant="secondary" className="h-8 px-3 text-xs" onClick={() => setDraft({ ...draft, day: dayKey(dayFromToday(1)) })}>{t("stop.useTomorrow")}</Button>}
        </div>
      )}
    </div>
  );

  if (plan && at) {
    const off = plan.action === "poweroff";
    const Icon = off ? Power : Pause;
    return (
      <div className={line}>
        <span className={"flex h-8 w-8 shrink-0 items-center justify-center rounded-lg " + (off ? "bg-red-500/20 text-red-700 dark:text-red-300" : "bg-amber-500/20 text-amber-700 dark:text-amber-300")}><Icon size={16} /></span>
        <span className="min-w-0 flex-1 basis-40 text-sm sm:basis-60">
          <b className="font-semibold">{sentence(at, plan.action)}</b>
          <span className="text-muted"> · {t(plan.mode.kind === "exact" ? "stop.evenUploading" : "stop.onceFinished")}</span>
        </span>
        <span className="flex gap-2 max-sm:w-full max-sm:*:flex-1">
          <Button variant="secondary" className="h-10 px-4" onClick={edit}>{t("stop.change")}</Button>
          <Button variant="ghost" className="h-9 px-3" onClick={() => void run(() => ipc.setScheduledStop(null))}>{t("stop.remove")}</Button>
        </span>
        <ErrorLine text={error} />
      </div>
    );
  }

  return (
    <div className={line}>
      {uploading || ov.after_current ? (
        <>
          <span className="text-sm font-medium">{t("stop.afterThis")}</span>
          <Segments
            label={t("stop.afterThis")}
            value={ov.after_current ?? null}
            options={[{ value: null, label: t("stop.goOn"), icon: ArrowUp, tone: "go" }, pause, ...poweroff]}
            onPick={(a) => void run(() => ipc.setAfterCurrent(a))}
          />
        </>
      ) : <span className="text-sm text-muted">{t("stop.idle")}</span>}
      <Button variant="secondary" className="ml-auto h-10 px-4 max-sm:w-full" icon={<CalendarClock size={16} />} onClick={edit}>{t("stop.schedule")}</Button>
      <ErrorLine text={error} />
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
