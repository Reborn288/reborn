// What «Escuchar» of «Buscar enlaces» needs, in the settings.
import { Download, Ear, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { formatBytes, links, type LinkListener } from "../lib/ipc";
import { useLinksError } from "../pages/linksShared";
import { Button, Notice, ProgressBar } from "./ui";

/** The optional download, with what it takes said before anything starts. */
export default function ListenCard() {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const [status, setStatus] = useState<LinkListener | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  const installing = status?.state === "installing";

  useEffect(() => {
    links.listener().then(setStatus).catch(() => {});
  }, []);
  useEffect(() => {
    if (!installing) return;
    const i = setInterval(() => links.listener().then(setStatus).catch(() => {}), 1000);
    return () => clearInterval(i);
  }, [installing]);

  async function act(what: () => Promise<LinkListener>) {
    setError(null);
    setConfirm(false);
    try {
      setStatus(await what());
    } catch (e) {
      setError(errorOf(e));
    }
  }
  if (!status) return null;
  const size = { download: formatBytes(status.download), disk: formatBytes(status.disk) };
  const problem = error ?? (status.error ? errorOf(status.error) : null);
  return (
    <section className="space-y-3 rounded-2xl border border-line bg-card p-4 shadow-card">
      <div className="flex flex-wrap items-start gap-3">
        <Ear size={18} className="mt-0.5 text-violet-600 dark:text-violet-400" />
        <div className="min-w-0 flex-1">
          <h3 className="text-sm font-semibold">{t("links.listening.title")}</h3>
          <p className="text-[13px] text-muted">{t(`links.listening.${status.state}`, size)}</p>
        </div>
        {status.state === "absent" && !confirm && <Button variant="secondary" icon={<Download size={15} />} onClick={() => setConfirm(true)}>{t("links.listening.install")}</Button>}
        {installing && <Button variant="secondary" onClick={() => act(links.listenerRemove)}>{t("links.listening.cancel")}</Button>}
        {status.state === "ready" && <Button variant="ghost" icon={<Trash2 size={15} />} onClick={() => act(links.listenerRemove)}>{t("links.listening.remove", size)}</Button>}
      </div>
      {confirm && status.state === "absent" && (
        <Notice tone="warn">
          <p>{t("links.listening.warning", size)}</p>
          <div className="mt-2 flex gap-2">
            <Button className="h-8 px-3 text-xs" onClick={() => act(links.listenerInstall)}>{t("links.listening.accept", size)}</Button>
            <Button variant="ghost" className="h-8 px-3 text-xs" onClick={() => setConfirm(false)}>{t("links.listening.no")}</Button>
          </div>
        </Notice>
      )}
      {installing && <><ProgressBar value={status.download ? status.done / status.download : 0} /><p className="text-xs text-muted">{t("links.listening.progress", { done: formatBytes(status.done), total: size.download })}</p></>}
      {problem && <Notice tone="bad">{problem}</Notice>}
    </section>
  );
}
