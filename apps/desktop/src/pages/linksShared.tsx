// Pieces of «Buscar enlaces» used for one title and for several at once.
import { Clapperboard, Cloud, Copy, Ear, Loader2, Play, Tv, Users, Zap } from "lucide-react";
import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Notice } from "../components/ui";
import { formatBytes, links, type LinkClip, type LinkDirect, type LinkHeard, type LinkKind, type LinkProvider, type LinkVersion, stremio } from "../lib/ipc";
import { copyText, hear, heardBefore, prepare, tiny } from "../lib/linkTools";
import { cx, errorText } from "./MediaRenamer";

const PROVIDERS: LinkProvider[] = ["torrentio", "peerflix", "addons", "nebula"];
const GB = 1024 ** 3;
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
export const missedNames = (names: string[], t: (key: string) => string) => names.map((n) => n.replace(":no_magnets", ` (${t("links.noMagnets")})`)).join(", ");

export interface SearchFilter { quality: number; maxGb: string; spanish: boolean }

/** Whether a version passes the filters. */
export function accepts(v: LinkVersion, { quality, maxGb, spanish }: SearchFilter): boolean {
  const limit = Number(maxGb.replace(",", ".")) || 0;
  return v.resolution >= quality
    && (!limit || v.size === null || v.size <= limit * GB)
    && (!spanish || v.audio.includes("cast") || v.audio.includes("esp"));
}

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
    stremio.list().then((all) => setAddons(all.map((a) => a.name).filter((name) => !/peerflix/i.test(name)))).catch(() => {});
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

/** Seconds as `1:02:03`. */
const clock = (s: number) => [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60].map((n) => String(n).padStart(2, "0")).join(":");

/** Opens the settings where listening is downloaded. */
export const ListenSettings = createContext<() => void>(() => {});

/** Plays a piece of a version as soon as it is shown; any track, and any moment. */
export function Listen({ v }: { v: LinkVersion }) {
  const toSettings = useContext(ListenSettings);
  const { t, i18n } = useTranslation();
  const errorOf = useLinksError();
  const [ready, setReady] = useState<boolean | null>(null);
  const [heard, setHeard] = useState<LinkHeard | null>(() => heardBefore(v) ?? null);
  const [clip, setClip] = useState<(LinkClip & { track: number; from: number }) | null>(null);
  const [detecting, setDetecting] = useState(false);
  const [playing, setPlaying] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const started = useRef(false);
  const names = useMemo(() => new Intl.DisplayNames([i18n.language], { type: "language", fallback: "code" }), [i18n.language]);
  const nameOf = (code: string) => {
    try {
      return names.of(code) ?? code;
    } catch {
      return code;
    }
  };

  useEffect(() => {
    links.listener().then((s) => {
      const can = s.state === "ready";
      setReady(can);
      if (can && !started.current) {
        started.current = true;
        void play(0);
      }
    }).catch(() => setReady(false));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function detect(again = false) {
    setDetecting(true);
    setError(null);
    try {
      setHeard(await hear(v, again));
    } catch (e) {
      setError(errorOf(e));
    }
    setDetecting(false);
  }
  async function play(track: number) {
    const duration = heard?.duration ?? clip?.duration ?? 0;
    // another place each time, away from the opening
    const from = clip?.track === track && duration > 120 ? (clip.from + Math.floor(duration / 5)) % (duration - 60) : Math.floor(duration * 0.3);
    setPlaying(track);
    setError(null);
    try {
      await prepare(v);
      setClip({ ...await links.clip(v.id, track, from), track, from });
    } catch (e) {
      setError(errorOf(e));
    }
    setPlaying(null);
  }

  if (ready === null) return null;
  if (!ready) return <div><Notice action={<Button variant="secondary" className="h-8 px-3 text-xs" onClick={toSettings}>{t("links.seeDownload")}</Button>}>{t("links.error.listen_not_installed")}</Notice></div>;
  const tracks = heard?.tracks ?? clip?.tracks;
  return (
    <div className="space-y-2 rounded-xl bg-field/60 p-3">
      <div className="flex flex-wrap items-center gap-2">
        {detecting && <span className="flex items-center gap-2 text-xs text-muted" role="status"><Loader2 size={14} className="animate-spin" />{t("links.detecting")}</span>}
        {!tracks && <Button variant="ghost" className="h-8 px-3 text-xs" icon={<Play size={14} />} loading={playing === 0} disabled={playing !== null} onClick={() => play(0)}>{t("links.play")}</Button>}
        {!detecting && <Button variant="ghost" className="h-8 px-3 text-xs" icon={<Ear size={14} />} onClick={() => detect(heard !== null)}>{t(heard ? "links.detectAgain" : "links.listen")}</Button>}
      </div>
      {error && <Notice tone="bad">{error}</Notice>}
      {tracks && (
        <ul className="space-y-1.5">
          {tracks.map((a) => (
            <li key={a.track} className="flex flex-wrap items-center gap-2 text-[13px]">
              <span className="font-medium">{t("links.track", { n: a.track + 1 })}</span>
              <span className="text-xs text-muted">{t("links.tag", { tag: a.tag ? nameOf(a.tag) : "—" })} · {a.codec}</span>
              {a.samples > 0 && (a.language
                ? <span className={cx(chip, a.language === "es" ? tone.accent : tone.plain)}>{t("links.hears", { language: nameOf(a.language), p: Math.round(a.probability * 100), votes: a.votes, samples: a.samples })}</span>
                : <span className={cx(chip, tone.plain)}>{t("links.unclear")}</span>)}
              <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Play size={13} />} loading={playing === a.track} disabled={playing !== null} onClick={() => play(a.track)}>{t(clip?.track === a.track ? "links.playOther" : "links.play")}</Button>
            </li>
          ))}
        </ul>
      )}
      {heard && <p className="text-xs text-muted">{t("links.accentHint")}</p>}
      {clip && (
        <div>
          <p className="mb-1 text-xs text-muted">{t("links.playing", { n: clip.track + 1, at: clock(clip.from) })}</p>
          <audio key={`${clip.track}:${clip.from}`} controls autoPlay src={clip.audio} className="h-9 w-full max-w-md" />
        </div>
      )}
    </div>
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

/** The address of a file. Opening it here is asked about first: AllDebrid
 * would see this computer besides the one Reborn runs on. */
export function DirectLine({ direct }: { direct: LinkDirect }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line bg-emerald-500/5 px-3.5 py-1 text-xs">
      <span className="text-muted">{t("links.direct.label")}</span>
      <a href={direct.url} target="_blank" rel="noreferrer" className="min-w-0 flex-1 truncate text-violet-600 hover:underline dark:text-violet-400" title={direct.name} onClick={(e) => { if (!confirm(t("links.direct.confirm"))) e.preventDefault(); }} onAuxClick={(e) => { if (e.button === 1 && !confirm(t("links.direct.confirm"))) e.preventDefault(); }}>{direct.name}</a>
      <span className="text-muted">{formatBytes(direct.size)}</span>
      <Button variant="ghost" className="h-7 px-2 text-xs" icon={<Copy size={13} />} onClick={async () => setCopied(await copyText(direct.url))}>{t(copied ? "links.copied" : "links.direct.copy")}</Button>
    </div>
  );
}
