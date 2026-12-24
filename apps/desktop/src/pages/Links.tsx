// «Buscar enlaces»: look for a film or a series, see the versions there are,
// with Spain's Spanish first, and send the chosen ones to «Subir». Listening to the
// audio is optional: it needs a big download, offered in the settings.
import { ArrowLeft, Check, Copy, Hand, Layers, Search, X } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Card, Notice } from "../components/ui";
import { links, requests, type LinkKind, type LinkSheet, type LinkTitle, type RequestItem } from "../lib/ipc";
import { copyText } from "../lib/linkTools";
import { type BatchOrigin, type BatchTitle, forgetBatch, isAsked, LinksBatch, pairsOf, savedBatch, savedOrigin } from "./LinksBatch";
import { ListenSettings, OptionRow, Poster, selectClass, useLinksError } from "./linksShared";
import { cx } from "./MediaRenamer";

/** What to open: a title from «Peticiones» or «Catálogo», or a part of it. */
export interface LinkTarget {
  kind: LinkKind;
  tmdbId: number;
  season?: number;
  episode?: number;
  /** Start with what was asked for. */
  asked?: boolean;
}
/** Titles ticked in another page, to look for together. */
export interface LinkBatch { titles: BatchTitle[]; origin: Exclude<BatchOrigin, null> }

export default function Links({ target, batch, onBack, onUpload, onListenSettings }: { target: LinkTarget | null; batch: LinkBatch | null; onBack: (to: "requests" | "catalog") => void; onUpload: () => void; onListenSettings: () => void }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const [kind, setKind] = useState<LinkKind>(target?.kind ?? "movie");
  const [text, setText] = useState("");
  const [year, setYear] = useState("");
  const [titles, setTitles] = useState<LinkTitle[] | null>(null);
  const [sheet, setSheet] = useState<LinkSheet | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // several titles from another page, or the ones looked for before
  const [several, setSeveral] = useState<BatchTitle[] | "saved" | null>(batch?.titles ?? null);
  const [waiting, setWaiting] = useState(savedBatch);
  const [origin, setOrigin] = useState(batch?.origin ?? "requests");
  /** One of them, opened on its own. */
  const [single, setSingle] = useState<LinkTarget | null>(null);

  const open = useCallback(async (id: string, k: LinkKind) => {
    setBusy(true);
    setError(null);
    try {
      setSheet(await links.title(id, k));
    } catch (e) {
      setError(errorOf(e));
    } finally {
      setBusy(false);
    }
  }, [errorOf]);

  useEffect(() => {
    if (target) void open(`tmdb:${target.tmdbId}`, target.kind);
  }, [target, open]);

  async function find(k: LinkKind) {
    if (!text.trim()) return;
    setBusy(true);
    setError(null);
    setSheet(null);
    try {
      const found = await links.search(text, k);
      setTitles(found);
      // an address or an id names one title: open it
      if (found.length === 1 && /tt\d{5,}|themoviedb\.org/i.test(text)) {
        setKind(found[0]!.kind);
        await open(found[0]!.id, found[0]!.kind);
      }
    } catch (e) {
      setTitles(null);
      setError(errorOf(e));
    } finally {
      setBusy(false);
    }
  }

  const listed = titles?.filter((m) => !/^\d{4}$/.test(year.trim()) || m.year.startsWith(year.trim()));
  return (
    <ListenSettings.Provider value={onListenSettings}>
    <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 px-4 pt-5 pb-8 sm:px-6">
      <header>
        <h1 className="text-2xl font-bold tracking-tight">{t("links.title")}</h1>
        <p className="text-[13px] text-muted">{t("links.subtitle")}</p>
      </header>

      {several && (
        <div className={single ? "hidden" : "contents"}>
          <LinksBatch titles={several === "saved" ? null : several} origin={origin} onBack={() => onBack(origin)} onUpload={onUpload} onOpen={(b) => {
            const first = b.requests?.find((q) => q.season !== null && (q.status === "pending" || q.status === "in_progress"));
            setSingle({ kind: b.kind, tmdbId: b.tmdbId!, season: first?.season ?? undefined, episode: first?.episode ?? undefined });
            setSheet(null);
            void open(`tmdb:${b.tmdbId}`, b.kind);
          }} />
        </div>
      )}
      {single && <Button variant="ghost" className="self-start" icon={<ArrowLeft size={15} />} onClick={() => { setSingle(null); setSheet(null); setError(null); }}>{t("links.batch.backBatch")}</Button>}
      {!several && waiting > 0 && (
        <div className="flex gap-1 self-start">
          <Button variant="secondary" icon={<Layers size={15} />} onClick={() => { setSheet(null); setOrigin(savedOrigin() ?? "requests"); setSeveral("saved"); }}>{t("links.batch.resume", { count: waiting })}</Button>
          <Button variant="ghost" className="!px-2.5" icon={<X size={15} />} title={t("links.batch.forget")} aria-label={t("links.batch.forget")} onClick={() => { forgetBatch(); setWaiting(0); }} />
        </div>
      )}

      {!several && <form className="flex flex-wrap items-center gap-2 rounded-2xl border border-line bg-card p-3 shadow-card" onSubmit={(e) => { e.preventDefault(); void find(kind); }}>
        <div className="flex rounded-xl bg-field p-0.5" role="group" aria-label={t("links.kind")}>
          {(["movie", "series"] as const).map((k) => (
            <button key={k} type="button" aria-pressed={kind === k} onClick={() => { setKind(k); if (titles) void find(k); }} className={cx("rounded-lg px-3 py-1.5 text-[13px] font-medium", kind === k ? "bg-card text-ink shadow-sm" : "text-muted hover:text-ink")}>
              {t(`links.${k}`)}
            </button>
          ))}
        </div>
        <label className="relative min-w-48 flex-1">
          <Search size={15} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
          <input autoFocus value={text} onChange={(e) => setText(e.target.value)} placeholder={t("links.placeholder")} aria-label={t("links.placeholder")} className="h-10 w-full rounded-xl border border-line bg-field pr-3 pl-9 text-sm text-ink focus:border-violet-500 focus:outline-none" />
        </label>
        <input value={year} onChange={(e) => setYear(e.target.value)} inputMode="numeric" maxLength={4} placeholder={t("links.year")} aria-label={t("links.year")} className="h-10 w-20 rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none" />
        <Button type="submit" loading={busy} disabled={!text.trim()}>{t("links.search")}</Button>
      </form>}

      {error && <Notice tone="bad">{error}</Notice>}

      {single && busy && !sheet && <p className="py-8 text-center text-sm text-muted">{t("links.searching")}</p>}
      {sheet && (!several || single) ? (
        <TitleView key={sheet.id} sheet={sheet} target={single ?? target} onBack={titles && !single ? () => setSheet(null) : null} onUpload={onUpload} />
      ) : !several && listed && (listed.length === 0 ? (
        <p className="py-8 text-center text-sm text-muted">{t("links.noTitles")}</p>
      ) : (
        <ul className="grid grid-cols-2 gap-3 sm:grid-cols-4 lg:grid-cols-6">
          {listed.map((m) => (
            <li key={m.id}>
              <button type="button" disabled={busy} onClick={() => open(m.id, m.kind)} className="flex h-full w-full flex-col gap-2 rounded-2xl border border-line bg-card p-2 text-left shadow-card hover:border-violet-400">
                <Poster id={m.id} src={m.poster} kind={m.kind} className="aspect-[2/3] w-full" />
                <span className="px-1 text-[13px] font-medium">{m.name} {m.year && <span className="font-normal text-muted">({m.year})</span>}</span>
              </button>
            </li>
          ))}
        </ul>
      ))}

    </div>
    </ListenSettings.Provider>
  );
}

/** How much of a series is looked for. */
type Scope = "asked" | "all" | "season" | "episode";

/** The number of a title on another site, to open it or copy it. */
function SiteId({ name, id, url }: { name: string; id: string; url: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <span className="inline-flex items-center gap-1.5 rounded-lg border border-line px-2 py-0.5 text-xs">
      <a href={url} target="_blank" rel="noreferrer" className="font-medium text-muted hover:text-ink">{name}</a>
      <code>{id}</code>
      <button type="button" className="text-muted hover:text-ink" title={t(copied ? "links.copied" : "links.direct.copy")} aria-label={t("links.direct.copy")} onClick={async () => setCopied(await copyText(id))}>{copied ? <Check size={12} /> : <Copy size={12} />}</button>
    </span>
  );
}

function TitleView({ sheet, target, onBack, onUpload }: { sheet: LinkSheet; target: LinkTarget | null; onBack: (() => void) | null; onUpload: () => void }) {
  const { t } = useTranslation();
  const errorOf = useLinksError();
  const wanted = target && target.tmdbId === sheet.tmdb_id ? target : null;
  const first = sheet.seasons.find((s) => s.season === wanted?.season) ?? sheet.seasons.find((s) => s.season > 0) ?? sheet.seasons[0];
  const [season, setSeason] = useState(first?.season ?? 0);
  const episodes = sheet.seasons.find((s) => s.season === season)?.episodes ?? [];
  const [episode, setEpisode] = useState(wanted?.episode ?? first?.episodes[0]?.episode ?? 0);
  const [scope, setScope] = useState<Scope>(wanted?.episode !== undefined ? "episode" : "season");
  // what «Peticiones» asks of this title, whatever page it was opened from
  const [open, setOpen] = useState<RequestItem[] | null>(sheet.tmdb_id === null ? [] : null);
  const [askedSeason, setAskedSeason] = useState<number | null>(null);
  const [taking, setTaking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const series = sheet.kind === "series";
  const loadRequests = useCallback(async () => {
    if (sheet.tmdb_id === null) return [];
    const found = await requests.title(sheet.kind, sheet.tmdb_id).catch(() => null);
    const now = (found?.requests ?? []).filter((q) => q.status === "pending" || q.status === "in_progress");
    setOpen(now);
    return now;
  }, [sheet.kind, sheet.tmdb_id]);
  useEffect(() => {
    let active = true;
    void loadRequests().then((now) => active && now.length && sheet.kind === "series" && wanted?.asked && setScope("asked"));
    return () => { active = false; };
    // only when the title opens
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loadRequests]);
  const pending = open?.filter((q) => q.status === "pending") ?? [];
  const askedIn = sheet.seasons.map((s) => ({ season: s.season, n: s.episodes.filter((e) => isAsked(open ?? [], pairsOf(sheet, s.season, e))).length })).filter((s) => s.n > 0);

  // what to look for; another part of the title is another search
  const title: BatchTitle = {
    key: sheet.id, kind: sheet.kind, tmdbId: sheet.tmdb_id, name: sheet.name, year: sheet.year, poster: sheet.poster, sheet,
    requests: open?.length && (!series || scope === "asked") ? open : undefined,
    season: !series || scope === "all" ? undefined : scope === "asked" ? askedSeason ?? undefined : season,
    episode: series && scope === "episode" ? episode : undefined,
  };
  // the requests of a film may arrive once it is on screen
  const part = series ? `${scope}:${title.season}:${title.episode}` : `film:${!!title.requests}`;

  return (
    <>
      <Card className="flex gap-4 p-4">
        <Poster id={sheet.id} src={sheet.poster} kind={sheet.kind} className="h-36 w-24" />
        <div className="min-w-0 flex-1 space-y-1.5">
          {onBack && <Button variant="ghost" className="-ml-2 h-7 px-2 text-xs" icon={<ArrowLeft size={14} />} onClick={onBack}>{t("links.back")}</Button>}
          <h2 className="text-[17px] font-semibold">{sheet.name} {sheet.year && <span className="font-normal text-muted">({sheet.year})</span>}</h2>
          <div className="flex flex-wrap gap-2">
            {sheet.tmdb_id !== null && <SiteId name="TMDB" id={String(sheet.tmdb_id)} url={`https://www.themoviedb.org/${series ? "tv" : "movie"}/${sheet.tmdb_id}`} />}
            {/^tt\d+$/.test(sheet.id) && <SiteId name="IMDb" id={sheet.id} url={`https://www.imdb.com/title/${sheet.id}/`} />}
          </div>
          <p className="line-clamp-3 text-[13px] leading-relaxed text-ink/90">{sheet.overview}</p>
        </div>
      </Card>

      {pending.length > 0 && (
        <Notice tone="info" action={<Button variant="secondary" className="h-8 px-3 text-xs" icon={<Hand size={14} />} loading={taking} onClick={async () => {
          setTaking(true);
          setError(null);
          try {
            await requests.setStatusMany(pending.map((q) => q.id), "in_progress");
          } catch (e) {
            setError(errorOf(e));
          }
          await loadRequests();
          setTaking(false);
        }}>{t("requests.take")}</Button>}>{t("links.asked", { count: pending.length })}</Notice>
      )}
      {error && <Notice tone="bad">{error}</Notice>}
      {sheet.renumbered && <p className="text-xs text-muted">{t("links.renumbered")}</p>}
      {series && !sheet.seasons.length && <Notice tone="warn">{t("links.noEpisodes")}</Notice>}

      {series && (
        <section className="rounded-2xl border border-line bg-card px-4 py-1.5 shadow-card">
          <OptionRow label={t("links.want")}>
            {(["all", "season", "episode", "asked"] as const).filter((x) => x !== "asked" || askedIn.length > 0).map((x) => (
              <label key={x} className="flex items-center gap-2"><input type="radio" className="h-4 w-4 accent-violet-600" checked={scope === x} onChange={() => setScope(x)} />{t(`links.scope.${x}`)}</label>
            ))}
            {scope === "asked" && askedIn.length > 1 && (
              <select value={askedSeason ?? ""} aria-label={t("links.season")} className={selectClass} onChange={(e) => setAskedSeason(e.target.value === "" ? null : Number(e.target.value))}>
                <option value="">{t("links.everySeason")}</option>
                {askedIn.map((s) => <option key={s.season} value={s.season}>{s.season === 0 ? t("requests.specials") : t("requests.season", { s: s.season })} ({s.n})</option>)}
              </select>
            )}
            {(scope === "season" || scope === "episode") && (
              <select value={season} aria-label={t("links.season")} className={selectClass} onChange={(e) => {
                const s = Number(e.target.value);
                setSeason(s);
                setEpisode(sheet.seasons.find((x) => x.season === s)?.episodes[0]?.episode ?? 0);
              }}>
                {sheet.seasons.map((s) => <option key={s.season} value={s.season}>{s.season === 0 ? t("requests.specials") : t("requests.season", { s: s.season })}</option>)}
              </select>
            )}
            {scope === "episode" && (
              <select value={episode} aria-label={t("links.episode")} className={cx(selectClass, "min-w-0 max-w-80")} onChange={(e) => setEpisode(Number(e.target.value))}>
                {episodes.map((e) => <option key={e.episode} value={e.episode}>{e.episode}. {e.name}{e.date ? ` · ${e.date}` : ""}{e.in_reborn ? ` · ${t("links.inReborn")}` : ""}</option>)}
              </select>
            )}
          </OptionRow>
        </section>
      )}

      <LinksBatch key={part} origin={null} onBack={() => {}} onUpload={onUpload} titles={[title]} />
    </>
  );
}
