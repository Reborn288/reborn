// «Modo Turbo»: the BBR2 switch of Windows 11 (src-tauri/src/turbo.rs). It
// shows nothing on other systems or in the web interface.
import { Zap } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ipc, webUi, type TurboStatus } from "../lib/ipc";
import { Button, Notice, Switch } from "./ui";

// set when Windows refused to turn BBR2 on: the card is not offered again
const UNSUPPORTED = "reborn-turbo-unsupported";

export default function TurboCard() {
  const { t } = useTranslation();
  const [status, setStatus] = useState<TurboStatus | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<"cancelled" | "failed" | null>(null);

  useEffect(() => {
    if (webUi()) return;
    ipc.turboStatus().then(setStatus).catch(() => {});
  }, []);
  useEffect(() => {
    if (!confirm) return;
    const key = (e: KeyboardEvent) => e.key === "Escape" && setConfirm(false);
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [confirm]);

  if (!status?.available) return null;
  const on = status.enabled;
  // never hidden while it is on: it has to be possible to turn it off
  if (!on && localStorage.getItem(UNSUPPORTED)) {
    return error === "failed" ? <Notice tone="info">{t("turbo.unsupported")}</Notice> : null;
  }

  async function set(enabled: boolean) {
    setConfirm(false);
    setBusy(true);
    setError(null);
    try {
      setStatus(await ipc.turboSet(enabled));
    } catch (e) {
      setError(String(e) === "turbo_cancelled" ? "cancelled" : "failed");
      // what Windows says now, which a failure may have left half changed
      const now = await ipc.turboStatus().catch(() => null);
      if (enabled && String(e) !== "turbo_cancelled" && !now?.enabled) localStorage.setItem(UNSUPPORTED, "1");
      if (now) setStatus(now);
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      {error && <Notice tone={error === "cancelled" ? "info" : "bad"}>{t(`turbo.${error}`)}</Notice>}
      <div data-turbo={on ? "on" : "off"} className={"flex flex-wrap items-center gap-3.5 rounded-2xl border px-4 py-3.5 shadow-card " + (on ? "border-line bg-card" : "border-violet-500/40 bg-violet-500/10")}>
        <span className={"flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-violet-600 text-white " + (on ? "" : "turbo-beat")}>
          <Zap size={20} fill="currentColor" />
        </span>
        <div className="min-w-48 flex-1">
          <div className="flex items-center gap-2 text-[15px] font-semibold">
            {t("turbo.title")}
            {!on && <span className="rounded-full bg-violet-600 px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider text-white">{t("turbo.new")}</span>}
          </div>
          <p className="text-xs text-muted">{t("turbo.text")}</p>
        </div>
        <span className={"text-xs font-semibold " + (on ? "text-emerald-600 dark:text-emerald-400" : "text-muted")}>{t(on ? "turbo.on" : "turbo.off")}</span>
        <Switch checked={on} onChange={(next) => (next ? setConfirm(true) : void set(false))} label={t("turbo.title")} hideLabel disabled={busy} />
      </div>
      {confirm && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4" onClick={() => setConfirm(false)}>
          <div role="dialog" aria-modal="true" aria-label={t("turbo.ask")} className="fade-in max-h-full w-full max-w-lg overflow-y-auto rounded-2xl border border-line bg-card p-5 shadow-2xl" onClick={(e) => e.stopPropagation()}>
            <h2 className="text-lg font-semibold">{t("turbo.ask")}</h2>
            <p className="mt-3 rounded-xl border border-violet-500/30 bg-violet-500/10 p-3 text-sm">
              <strong>{t("turbo.whatTitle")}</strong> {t("turbo.what")}
            </p>
            <p className="mt-3 text-sm text-muted">{t("turbo.gain")}</p>
            <ul className="mt-2 list-disc space-y-1.5 pl-5 text-sm">
              {(["whole", "admin", "problems", "stays"] as const).map((k) => <li key={k}>{t(`turbo.warn.${k}`)}</li>)}
            </ul>
            <div className="mt-5 flex justify-end gap-2">
              <Button variant="secondary" autoFocus onClick={() => setConfirm(false)}>{t("turbo.notNow")}</Button>
              <Button onClick={() => void set(true)}>{t("turbo.activate")}</Button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
