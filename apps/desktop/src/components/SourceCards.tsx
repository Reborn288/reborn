// Where «Buscar enlaces» looks, in the settings: PeLis, Peerflix and Nebula.
import { Clapperboard, Cloud, RefreshCw, Rss, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { externalLink, links, type LinkNebula, stremio, type StremioSavedAddon } from "../lib/ipc";
import { nebulaStop } from "../lib/linkTools";
import { useLinksError } from "../pages/linksShared";
import { Button, Notice, PasswordInput } from "./ui";

/** Services with a personal manifest. */
const SERVICES = {
  pelis: { manifest: /^https:\/\/pelis-addon\.com\/[\w-]{8,128}\/manifest\.json$/, configure: "pelis-addon.com/configure", Icon: Clapperboard },
  peerflix: { manifest: /^https:\/\/addon\.peerflix\.mov\/[^\s/?#]+\/manifest\.json$/, configure: "addon.peerflix.mov/configure", Icon: Rss },
};
type Service = keyof typeof SERVICES;
// by its address, which only the backend sees: another addon may have a
// similar name («Mis Pelis»), and saving here removes the one before
const isOf = (service: Service, a: StremioSavedAddon) => a.service === service;

/** The personal manifest of a service. It is one more saved addon: its address
 * may be a key, so it goes to the backend and never comes back. */
export function ManifestCard({ service }: { service: Service }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const { manifest, configure, Icon } = SERVICES[service];
  const [saved, setSaved] = useState<StremioSavedAddon[] | null>(null);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const load = () => stremio.list().then((all) => setSaved(all.filter((a) => isOf(service, a))));
  useEffect(() => {
    load().catch((e) => setError(errorOf(e)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const on = saved ?? [];

  async function act(what: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await what();
      await load();
    } catch (e) {
      setError(errorOf(e));
    }
    setBusy(false);
  }
  const save = () => act(async () => {
    const url = text.trim().replace(/^stremio:\/\//, "https://");
    if (!manifest.test(url)) throw `${service}_url_invalid`;
    const { saved: now } = await stremio.connect(url);
    if (!now) throw "addon_store_unavailable";
    setText("");
    // a new manifest takes the place of the old one
    for (const old of on) if (old.id !== now.id) await stremio.remove(old.id);
  });
  return (
    <section className="space-y-3 rounded-2xl border border-line bg-card p-4 shadow-card">
      <div className="flex flex-wrap items-start gap-3">
        <Icon size={18} className="mt-0.5 text-violet-600 dark:text-violet-400" />
        <div className="min-w-0 flex-1">
          <h3 className="text-sm font-semibold">{t(`links.${service}.title`)}</h3>
          <p className="text-[13px] text-muted">{t(`links.${service}.${on.length ? "on" : "off"}`)}</p>
          <p className="text-xs text-muted">{t(`links.${service}.hint`)} <a href={`https://${configure}`} target="_blank" rel="noreferrer" onClick={externalLink(`https://${configure}`)} className="text-violet-600 hover:underline dark:text-violet-400">{configure}</a></p>
        </div>
        {on.length > 0 && <Button variant="ghost" icon={<Trash2 size={15} />} disabled={busy} onClick={() => act(async () => { for (const a of on) await stremio.remove(a.id); })}>{t("links.manifest.remove")}</Button>}
      </div>
      <form className="flex flex-wrap items-center gap-2" onSubmit={(e) => { e.preventDefault(); void save(); }}>
        <div className="min-w-60 flex-1"><PasswordInput value={text} aria-label={t(`links.${service}.manifest`)} placeholder={t(on.length ? "links.manifest.change" : `links.${service}.manifest`)} onChange={(e) => setText(e.target.value)} /></div>
        <Button type="submit" variant="secondary" loading={busy} disabled={!text.trim()}>{t("links.manifest.save")}</Button>
      </form>
      {error && <Notice tone="bad">{error}</Notice>}
    </section>
  );
}

const clockOf = (ms: number, locale: string) => new Date(ms).toLocaleString(locale, { dateStyle: "short", timeStyle: "short" });

/** The catalog of Nebula: how it is, and bringing it up to date now. */
export function NebulaCard() {
  const { t, i18n } = useTranslation();
  const errorOf = useLinksError();
  const [status, setStatus] = useState<LinkNebula | null>(null);
  const [error, setError] = useState<string | null>(null);
  const updating = status?.updating ?? false;
  useEffect(() => {
    links.nebula().then(setStatus).catch(() => {});
  }, []);
  useEffect(() => {
    if (!updating) return;
    const i = setInterval(() => links.nebula().then(setStatus).catch(() => {}), 1500);
    return () => clearInterval(i);
  }, [updating]);
  if (!status) return null;
  const stop = nebulaStop();
  const problem = error ?? (status.error ? errorOf(status.error) : null);
  return (
    <section className="space-y-3 rounded-2xl border border-line bg-card p-4 shadow-card">
      <div className="flex flex-wrap items-start gap-3">
        <Cloud size={18} className="mt-0.5 text-violet-600 dark:text-violet-400" />
        <div className="min-w-0 flex-1">
          <h3 className="text-sm font-semibold">{t("links.nebula.title")}</h3>
          <p className="text-[13px] text-muted">
            {updating ? t("links.nebula.updating") : status.ready ? t("links.nebula.ready", { n: status.links.toLocaleString(i18n.language), when: clockOf(status.updated * 1000, i18n.language) }) : t("links.nebula.absent")}
          </p>
          <p className="text-xs text-muted">{t("links.nebula.hint")}</p>
        </div>
        <Button variant="secondary" icon={<RefreshCw size={15} />} loading={updating} disabled={updating} onClick={async () => {
          setError(null);
          try {
            setStatus(await links.nebulaUpdate());
          } catch (e) {
            setError(errorOf(e));
          }
        }}>{t("links.nebula.update")}</Button>
      </div>
      {stop && <Notice tone="warn">{errorOf(stop.why)} {t("links.nebula.until", { when: clockOf(stop.until, i18n.language) })}</Notice>}
      {problem && !updating && <Notice tone="bad">{problem}</Notice>}
    </section>
  );
}
