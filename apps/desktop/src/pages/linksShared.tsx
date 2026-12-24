// Pieces of «Buscar enlaces» used for one title and for several at once.
import { Clapperboard, Cloud, Copy, Tv, Users, Zap } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import Modal from "../components/Modal";
import { Button } from "../components/ui";
import { formatBytes, webUi, links, type LinkDirect, type LinkKind, type LinkProvider, type LinkVersion, openExternal, stremio } from "../lib/ipc";
import type { SearchFilter } from "../lib/linkGoals";
import { copyText, tiny } from "../lib/linkTools";
import { cx, errorText } from "./MediaRenamer";

const PROVIDERS: LinkProvider[] = ["torrentio", "peerflix", "addons", "nebula"];
export const selectClass = "h-8 rounded-lg border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none";
export const chip = "inline-flex shrink-0 items-center gap-1 rounded-md px-1.5 py-px text-[11px] font-medium ring-1";
export const tone = {
  plain: "bg-field text-muted ring-line",
  good: "bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:ring-emerald-900/60",
  bad: "bg-red-50 text-red-700 ring-red-200 dark:bg-red-950/40 dark:text-red-300 dark:ring-red-900/60",
  warn: "bg-amber-50 text-amber-800 ring-amber-300 dark:bg-amber-950/40 dark:text-amber-300 dark:ring-amber-700/60",
  accent: "bg-violet-50 text-violet-700 ring-violet-200 dark:bg-violet-950/40 dark:text-violet-300 dark:ring-violet-900/60",
};

export function useLinksError() {
  const { t } = useTranslation();
  return useCallback(
    (e: unknown) => {
      const key = `links.error.${errorText(e)}`;
      const text = t(key);
      return text === key ? errorText(e) : text;
    },
    [t],
  );
}

/** What is chosen in the filters is remembered on this computer. */
export function useStored<T>(name: string, initial: T): [T, (v: T) => void] {
  const key = `reborn.links.${name}`;
  const [value, setValue] = useState<T>(() => {
    try {
      const saved = localStorage.getItem(key);
      return saved === null ? initial : (JSON.parse(saved) as T);
    } catch {
      return initial;
    }
  });
  return [value, (v) => {
    setValue(v);
    try {
      localStorage.setItem(key, JSON.stringify(v));
    } catch { /* private window: only for now */ }
  }];
}

export function Poster({ id, src, kind, className }: { id: string; src?: string | null; kind: LinkKind; className: string }) {
  const [image, setImage] = useState<string | null>(src ?? null);
  useEffect(() => {
    if (src) return setImage(src);
    let active = true;
    setImage(null);
    if (!id) return;
    links.poster(id).then((url) => active && setImage(url)).catch(() => {});
    return () => { active = false; };
  }, [id, src]);
  return image ? (
    <img src={image} alt="" referrerPolicy="no-referrer" onError={() => setImage(null)} className={cx("shrink-0 rounded-lg bg-field object-cover", className)} />
  ) : (
    <div className={cx("flex shrink-0 items-center justify-center rounded-lg bg-field text-muted", className)}>{kind === "series" ? <Tv size={22} /> : <Clapperboard size={22} />}</div>
  );
}

/** The names of the sources that gave nothing, with the reason when it is known. */
export const missedNames = (names: string[], t: (key: string) => string) => names.map((n) => n
  .replace(/:no_magnets$/, ` (${t("links.noMagnets")})`)
  .replace(/:resting$/, ` (${t("links.resting")})`)
  .replace(/:updating$/, ` (${t("links.updating")})`)).join(", ");

/** Quality, size, language and sources. A batch has its own filters: nobody looks at each of its titles. */
export function useSearchOptions(batch = false) {
  const own = batch ? "batch." : "";
  const [providers, setProviders] = useStored<LinkProvider[]>("providers4", PROVIDERS);
  const [quality, setQuality] = useStored(`${own}quality`, batch ? 1080 : 0);
  const [maxGb, setMaxGb] = useStored(`${own}maxGb`, "");
  const [spanish, setSpanish] = useStored(`${own}spanish`, false);
  const [anyLanguage, setAnyLanguage] = useStored("anyLanguage", false);
  const [max, setMax] = useStored("max", 8);
  return { providers, setProviders, anyLanguage, setAnyLanguage, max: Math.min(Math.max(Math.round(max) || 8, 1), 100), setMax, filter: { quality, maxGb, spanish } satisfies SearchFilter, setQuality, setMaxGb, setSpanish };
}

export function OptionRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid gap-x-3 gap-y-1 text-[13px] text-muted sm:grid-cols-[6rem_1fr] sm:items-center">
      <span>{label}</span>
      <div className="flex min-h-9 flex-wrap items-center gap-x-4 gap-y-2">{children}</div>
    </div>
  );
}

export function SearchOptions({ options: o, disabled, children, more, sources: visible }: { options: ReturnType<typeof useSearchOptions>; disabled?: boolean; children?: ReactNode; more?: ReactNode; sources?: boolean }) {
  const { t } = useTranslation();
  // the saved addons go by their name, and only when there are some
  const [addons, setAddons] = useState<string[]>([]);
  useEffect(() => {
    stremio.list().then((all) => setAddons(all.filter((a) => a.service !== "peerflix").map((a) => a.name))).catch(() => {});
  }, []);
  const sources = (
    <OptionRow label={t("links.sources")}>
      {PROVIDERS.filter((p) => p !== "addons" || addons.length > 0).map((p) => (
        <Tick key={p} checked={o.providers.includes(p)} label={p === "addons" ? addons.join(", ") : t(`links.provider.${p}`)} onChange={(on) => o.setProviders(on ? [...o.providers, p] : o.providers.filter((x) => x !== p))} />
      ))}
    </OptionRow>
  );
  return (
    <fieldset disabled={disabled} className="space-y-1">
      <OptionRow label={t("links.qualityRow")}>
        <select value={o.filter.quality} onChange={(e) => o.setQuality(Number(e.target.value))} aria-label={t("links.quality")} className={selectClass}>
          <option value={0}>{t("links.anyQuality")}</option>
          <option value={2160}>2160p (4K)</option>
          {[1080, 720, 480].map((q) => <option key={q} value={q}>{t("links.atLeast", { q: `${q}p` })}</option>)}
        </select>
        <label className="flex items-center gap-2">{t("links.maxSize")}
          <input value={o.filter.maxGb} inputMode="decimal" placeholder="—" onChange={(e) => o.setMaxGb(e.target.value)} className="h-8 w-16 rounded-lg border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none" />GB
        </label>
        <Tick checked={o.filter.spanish} onChange={o.setSpanish} label={t("links.onlySpanish")} />
        {children}
      </OptionRow>
      {visible && sources}
      <details className="text-[13px] text-muted">
        <summary className="cursor-pointer py-1 hover:text-ink">{t("links.more")}</summary>
        {!visible && sources}
        <OptionRow label={t("links.list")}>
          <label className="flex items-center gap-2">{t("links.maxShown")}
            <input type="number" min={1} max={100} value={o.max} onChange={(e) => o.setMax(Number(e.target.value))} className="h-8 w-16 rounded-lg border border-line bg-field px-2 text-sm text-ink focus:border-violet-500 focus:outline-none" />
          </label>
          <Tick checked={o.anyLanguage} onChange={o.setAnyLanguage} label={t("links.anyLanguage")} />
        </OptionRow>
        {more}
      </details>
    </fieldset>
  );
}

export function Tick({ checked, onChange, label }: { checked: boolean; onChange: (on: boolean) => void; label: string }) {
  return (
    <label className="flex items-center gap-2">
      <input type="checkbox" className="h-4 w-4 accent-violet-600" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      {label}
    </label>
  );
}

/** What is known of a version, as small labels. */
export function VersionTags({ v, series }: { v: LinkVersion; series: boolean }) {
  const { t } = useTranslation();
  const small = tiny(v, series);
  return (
    <>
      {v.quality && <span className={cx(chip, tone.accent, "font-semibold")}>{v.quality}</span>}
      {v.size !== null && <span className={cx(chip, small ? tone.bad : tone.plain)} title={small ? t("links.tiny") : undefined}>{formatBytes(v.size)}</span>}
      {v.audio.map((a) => (
        <span key={a} className={cx(chip, a === "cast" || a === "esp" ? tone.good : tone.plain)} title={v.declared ? t("links.declared") : undefined}>{t(`links.audio.${a}`)}{v.declared && "?"}</span>
      ))}
      {v.nebula
        ? <span className={cx(chip, tone.good)} title={t("links.onFichier")}><Cloud size={11} />1fichier</span>
        : v.cached === true ? <span className={cx(chip, tone.good)}><Zap size={11} />{t("links.ready")}</span>
          : v.cached === false && <span className={cx(chip, tone.plain)}>{t("links.notReady")}</span>}
      {v.warnings.map((w) => <span key={w} className={cx(chip, tone.bad)} title={v.details ?? undefined}>{t(`links.warning.${w}`)}</span>)}
      {v.torrent && <span className={cx(chip, tone.plain)} title={t("links.seeders", { count: v.seeders })}><Users size={11} />{v.seeders}</span>}
      <span className={cx(chip, tone.plain)} title={t("links.foundIn", { names: v.found_in.join(", ") })}>{v.found_in.join(" + ")}</span>
    </>
  );
}

/** Asked before an address of AllDebrid is used outside Reborn. The browser's
 * own `confirm` does not wait for the answer in the desktop app. */
export function AskFirst({ onYes, onClose }: { onYes: () => void; onClose: () => void }) {
  const { t } = useTranslation();
  return (
    <Modal title={t("links.direct.askTitle")} onClose={onClose}>
      <div className="space-y-4 p-5">
        <p className="text-sm leading-relaxed">{t("links.direct.confirm")}</p>
        <div className="flex justify-end gap-2">
          <Button variant="secondary" onClick={onClose}>{t("common.cancel")}</Button>
          <Button onClick={() => { onClose(); onYes(); }}>{t("links.direct.goOn")}</Button>
        </div>
      </div>
    </Modal>
  );
}

/** The address of a file. Opening it here is asked about first: AllDebrid
 * would see this computer besides the one Reborn runs on. */
export function DirectLine({ direct }: { direct: LinkDirect }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const [asking, setAsking] = useState(false);
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line bg-emerald-500/5 px-3.5 py-1 text-xs">
      <span className="text-muted">{t("links.direct.label")}</span>
      {webUi()
        ? <button type="button" className="min-w-0 flex-1 truncate text-left text-violet-600 hover:underline dark:text-violet-400" title={direct.name} onClick={() => setAsking(true)}>{direct.name}</button>
        // the desktop app only opens the pages it knows
        : <span className="min-w-0 flex-1 truncate" title={direct.name}>{direct.name}</span>}
      <span className="text-muted">{formatBytes(direct.size)}</span>
      <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Copy size={13} />} onClick={async () => setCopied(await copyText(direct.url))}>{t(copied ? "links.copied" : "links.direct.copy")}</Button>
      {asking && <AskFirst onYes={() => void openExternal(direct.url)} onClose={() => setAsking(false)} />}
    </div>
  );
}
