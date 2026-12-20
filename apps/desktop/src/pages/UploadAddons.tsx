import { ImageOff } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Notice, Section } from "../components/ui";
import { stremio, type StremioAddon, type StremioEpisode, type StremioKind, type StremioStreams, type StremioTitle, type StremioSavedAddon } from "../lib/ipc";
import { errorText } from "./MediaRenamer";

const inputClass = "h-10 w-full rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none";
const fieldClass = "flex min-w-0 flex-col gap-1 text-[13px] text-muted";
const PAGE_SIZE = 24;
const errorKeys = new Set([
  "addon_url_invalid", "addon_unavailable", "addon_invalid_response",
  "addon_no_stream_resource", "addon_selection_invalid",
  "addon_store_unavailable", "addon_store_missing",
]);

function Poster({ id }: { id?: number }) {
  const frame = useRef<HTMLDivElement>(null);
  const [image, setImage] = useState<string | null>(null);

  useEffect(() => {
    if (id == null || !frame.current) return;
    let active = true;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry?.isIntersecting) return;
      observer.disconnect();
      void stremio.poster(id).then((url) => {
        if (active) setImage(url);
      }).catch(() => {});
    }, { rootMargin: "160px" });
    observer.observe(frame.current);
    return () => {
      active = false;
      observer.disconnect();
    };
  }, [id]);

  return (
    <div ref={frame} className="relative grid aspect-[2/3] place-items-center overflow-hidden bg-field">
      {image ? (
        <img src={image} alt="" decoding="async" className="absolute inset-0 size-full object-cover" onError={() => setImage(null)} />
      ) : (
        <ImageOff size={25} className="text-muted/45" aria-hidden="true" />
      )}
    </div>
  );
}

interface Props {
  disabled: boolean;
  onAdd: (streamId: number, kind: StremioKind) => Promise<boolean>;
  onClose: () => void;
}

export default function UploadAddons({ disabled, onAdd, onClose }: Props) {
  const { t } = useTranslation();
  const [url, setUrl] = useState("");
  const [addon, setAddon] = useState<StremioAddon | null>(null);
  const [kind, setKind] = useState<StremioKind>("movie");
  const [catalogId, setCatalogId] = useState("");
  const [query, setQuery] = useState("");
  const [titles, setTitles] = useState<StremioTitle[] | null>(null);
  const [page, setPage] = useState(0);
  const [titleId, setTitleId] = useState("");
  const [episodes, setEpisodes] = useState<StremioEpisode[] | null>(null);
  const [videoId, setVideoId] = useState("");
  const [sources, setSources] = useState<StremioStreams | null>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const [action, setAction] = useState<"connect" | "remove" | "catalog" | "episodes" | "streams" | "add" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<StremioSavedAddon[]>([]);
  const [persisted, setPersisted] = useState(true);

  useEffect(() => {
    let active = true;
    void stremio.list().then((items) => {
      if (!active) return;
      setSaved((current) => [...current, ...items.filter((item) => !current.some((entry) => entry.id === item.id))]);
    }).catch(() => {
      if (active) setError("addon_store_unavailable");
    });
    return () => { active = false; };
  }, []);

  const locked = disabled || action !== null;
  const catalogs = addon?.catalogs.filter((c) => c.kind === kind) ?? [];
  const catalog = catalogs.find((c) => c.id === catalogId);
  const pageCount = Math.ceil((titles?.length ?? 0) / PAGE_SIZE);
  const chosenTitle = titles?.find((title) => title.id === titleId);

  function clearSources() {
    setSources(null);
    setSelected(null);
    setError(null);
  }

  function chooseVideo(id: string) {
    setVideoId(id);
    clearSources();
  }

  function clearCatalog() {
    setTitles(null);
    setPage(0);
    setTitleId("");
    setEpisodes(null);
    chooseVideo("");
  }

  async function run(next: NonNullable<typeof action>, task: () => Promise<void>) {
    if (locked) return;
    setError(null);
    setAction(next);
    try {
      await task();
    } catch (e) {
      const code = errorText(e);
      setError(errorKeys.has(code) ? code : "addon_unavailable");
    } finally {
      setAction(null);
    }
  }

  function showAddon(result: StremioAddon, isSaved: boolean) {
    const initialKind = result.types[0] ?? "movie";
    setAddon(result);
    setPersisted(isSaved);
    setKind(initialKind);
    setCatalogId(result.catalogs.find((c) => c.kind === initialKind)?.id ?? "");
    setUrl("");
    setQuery("");
    clearCatalog();
  }

  function connect() {
    void run("connect", async () => {
      const { addon: result, saved: savedAddon } = await stremio.connect(url.trim());
      if (savedAddon) {
        setSaved((items) => [savedAddon, ...items.filter((item) => item.id !== savedAddon.id)]);
      }
      showAddon(result, !!savedAddon);
    });
  }

  function openSaved(item: StremioSavedAddon) {
    void run("connect", async () => {
      showAddon(await stremio.open(item.id), true);
    });
  }

  function removeSaved(item: StremioSavedAddon) {
    void run("remove", async () => {
      await stremio.remove(item.id);
      setSaved((items) => items.filter((entry) => entry.id !== item.id));
    });
  }

  function browse() {
    if (!catalog || (catalog.search_required && !query.trim())) return;
    clearCatalog();
    void run("catalog", async () => {
      setTitles(await stremio.catalog(kind, catalog.id, query.trim() || undefined));
    });
  }

  function selectTitle(id: string) {
    setTitleId(id);
    setEpisodes(null);
    if (!id || kind === "movie" || !addon?.episode_catalog) {
      chooseVideo(id);
      return;
    }
    chooseVideo("");
    void run("episodes", async () => setEpisodes(await stremio.episodes(id)));
  }

  function findSources() {
    if (!videoId.trim()) return;
    clearSources();
    void run("streams", async () => setSources(await stremio.streams(kind, videoId.trim())));
  }

  function addSelected() {
    if (selected === null) return;
    void run("add", async () => {
      if (!await onAdd(selected, kind)) return;
      setSelected(null);
      setSources((current) => {
        if (!current) return null;
        const remaining = current.streams.filter((stream) => stream.id !== selected);
        return remaining.length || current.unsupported ? { ...current, streams: remaining } : null;
      });
    });
  }

  return (
    <Section
      title={t("upload.addons.title")}
      aside={<Button variant="ghost" disabled={locked} onClick={onClose}>{t("common.cancel")}</Button>}
    >
      {addon ? (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm font-semibold text-ink">{addon.name}</p>
            <Button variant="ghost" disabled={locked} onClick={() => {
              setAddon(null);
              setQuery("");
              clearCatalog();
            }}>{t("upload.addons.change")}</Button>
          </div>
          {!persisted && <Notice tone="warn">{t("upload.addons.sessionOnly")}</Notice>}

          <form onSubmit={(event) => {
            event.preventDefault();
            browse();
          }}>
            <fieldset disabled={locked} className="flex flex-wrap items-end gap-2">
              <label className={fieldClass}>
                {t("upload.addons.kind")}
                <select className={inputClass} value={kind} onChange={(event) => {
                  const nextKind = event.target.value as StremioKind;
                  setKind(nextKind);
                  setCatalogId(addon.catalogs.find((c) => c.kind === nextKind)?.id ?? "");
                  setQuery("");
                  clearCatalog();
                }}>
                  {addon.types.map((type) => <option key={type} value={type}>{t(`upload.addons.${type}`)}</option>)}
                </select>
              </label>
              {catalog && (
                <>
                  <label className={`${fieldClass} min-w-44 flex-1`}>
                    {t("upload.addons.catalog")}
                    <select className={inputClass} value={catalog.id} onChange={(event) => {
                      setCatalogId(event.target.value);
                      setQuery("");
                      clearCatalog();
                    }}>
                      {catalogs.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                    </select>
                  </label>
                  {catalog.search && (
                    <label className={`${fieldClass} min-w-44 flex-1`}>
                      {t("upload.addons.search")}
                      <input className={inputClass} value={query} required={catalog.search_required} maxLength={150} onChange={(event) => setQuery(event.target.value)} />
                    </label>
                  )}
                  <Button type="submit" variant="secondary" loading={action === "catalog"} disabled={locked || (catalog.search_required && !query.trim())}>{t("upload.addons.browse")}</Button>
                </>
              )}
            </fieldset>
          </form>

          {titles?.length === 0 && <p role="status" className="text-sm text-muted">{t("upload.addons.emptyCatalog")}</p>}
          {!!titles?.length && (
            <div className="space-y-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p className="text-[13px] font-medium text-muted">{t("upload.addons.catalogTitle")}</p>
                {pageCount > 1 && (
                  <div className="flex items-center gap-2">
                    <Button variant="ghost" className="h-8 px-2" disabled={locked || page === 0} onClick={() => setPage(page - 1)}>{t("upload.addons.previousPage")}</Button>
                    <span role="status" className="text-xs tabular-nums text-muted">{t("upload.addons.catalogPage", { page: page + 1, total: pageCount })}</span>
                    <Button variant="ghost" className="h-8 px-2" disabled={locked || page + 1 >= pageCount} onClick={() => setPage(page + 1)}>{t("upload.addons.nextPage")}</Button>
                  </div>
                )}
              </div>
              <ul key={page} className="grid max-h-[28rem] grid-cols-2 gap-3 overflow-y-auto p-1 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6">
                {titles.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE).map((title) => (
                  <li key={title.id} className="min-w-0">
                    <button
                      type="button"
                      disabled={locked}
                      aria-pressed={titleId === title.id}
                      onClick={() => selectTitle(title.id)}
                      title={title.name}
                      className={`size-full overflow-hidden rounded-xl border text-left transition focus-visible:outline-2 focus-visible:outline-violet-500 ${titleId === title.id ? "border-violet-500 ring-2 ring-violet-500/30" : "border-line hover:border-violet-400"}`}
                    >
                      <Poster key={title.poster_id} id={title.poster_id} />
                      <span className="block truncate bg-card px-2 py-2 text-xs font-medium text-ink">{title.name}</span>
                    </button>
                  </li>
                ))}
              </ul>
              {chosenTitle && <p className="text-sm font-medium text-ink">{chosenTitle.name}</p>}
              {action === "episodes" && <p role="status" className="pb-2 text-sm text-muted">{t("upload.addons.loadingEpisodes")}</p>}
              {!!episodes?.length && (
                <label className={`${fieldClass} min-w-44 flex-1`}>
                  {t("upload.addons.episode")}
                  <select className={inputClass} value={episodes.some((e) => e.id === videoId) ? videoId : ""} disabled={locked} onChange={(event) => chooseVideo(event.target.value)}>
                    <option value="">{t("upload.addons.chooseEpisode")}</option>
                    {episodes.map((e) => (
                      <option key={e.id} value={e.id}>
                        {e.season != null && e.episode != null ? t("upload.addons.episodeTitle", { ...e, title: e.title || e.id }) : e.title || e.id}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              {episodes?.length === 0 && <p role="status" className="text-sm text-muted">{t("upload.addons.emptyEpisodes")}</p>}
            </div>
          )}

          <form className="flex flex-wrap items-end gap-2" onSubmit={(event) => {
            event.preventDefault();
            findSources();
          }}>
            <label className={`${fieldClass} min-w-44 flex-1`}>
              {t("upload.addons.videoId")}
              <input
                className={inputClass}
                value={videoId}
                disabled={locked}
                placeholder={kind === "series" ? "tt1234567:1:2" : "tt1234567"}
                spellCheck={false}
                maxLength={150}
                onChange={(event) => chooseVideo(event.target.value)}
              />
            </label>
            <Button type="submit" variant="secondary" loading={action === "streams"} disabled={locked || !videoId.trim()}>{t("upload.addons.find")}</Button>
          </form>

          {sources && (sources.streams.length > 0 ? (
            <fieldset disabled={locked} className="space-y-2">
              <legend className="mb-1 text-[13px] font-medium text-muted">{t("upload.addons.sources")}</legend>
              <div className="max-h-60 space-y-2 overflow-auto">
                {sources.streams.map((stream) => (
                  <label key={stream.id} className="flex cursor-pointer items-start gap-2 rounded-xl border border-line p-2 text-sm has-checked:border-violet-500">
                    <input className="mt-1 accent-violet-600" type="radio" name="addon-stream" checked={selected === stream.id} onChange={() => setSelected(stream.id)} />
                    <span className="min-w-0 break-words">
                      {stream.name || t("upload.addons.source")}
                      {stream.description && <small className="block text-muted">{stream.description}</small>}
                    </span>
                  </label>
                ))}
              </div>
              <Button loading={action === "add"} disabled={locked || selected === null} onClick={addSelected}>{t("upload.addons.add")}</Button>
            </fieldset>
          ) : !sources.unsupported && (
            <p role="status" className="text-sm text-muted">{t("upload.addons.emptySources")}</p>
          ))}
          {!!sources?.unsupported && (
            <p role="status" className="text-sm text-muted">{t("upload.addons.unsupported", { count: sources.unsupported })}</p>
          )}
        </div>
      ) : (
        <>
        {saved.length > 0 && (
          <div className="mb-4 space-y-2">
            <p className="text-sm font-medium text-ink">{t("upload.addons.saved")}</p>
            <ul className="space-y-2">
              {saved.map((item) => (
                <li key={item.id} className="flex items-center justify-between gap-2 rounded-xl border border-line p-2">
                  <span className="truncate px-1 text-sm text-ink">{item.name}</span>
                  <div className="flex gap-1">
                    <Button variant="secondary" className="h-8 px-3" disabled={locked} aria-label={t("upload.addons.openNamed", { name: item.name })} onClick={() => openSaved(item)}>{t("upload.addons.open")}</Button>
                    <Button variant="ghost" className="h-8 px-3" disabled={locked} aria-label={t("upload.addons.removeNamed", { name: item.name })} onClick={() => removeSaved(item)}>{t("upload.addons.remove")}</Button>
                  </div>
                </li>
              ))}
            </ul>
          </div>
        )}
        <form className="flex flex-wrap items-end gap-2" onSubmit={(event) => {
          event.preventDefault();
          connect();
        }}>
          <label className={`${fieldClass} min-w-44 flex-1`}>
            {t("upload.addons.manifest")}
            <input
              type="password"
              autoComplete="off"
              aria-describedby="stremio-manifest-help"
              placeholder="https://addon.example/manifest.json"
              className={inputClass}
              value={url}
              disabled={locked}
              onChange={(event) => setUrl(event.target.value)}
            />
          </label>
          <Button type="submit" loading={action === "connect"} disabled={locked || !url.trim()}>{t("upload.addons.connect")}</Button>
          <p id="stremio-manifest-help" className="w-full text-xs text-muted">{t("upload.addons.hint")}</p>
        </form>
        </>
      )}
      {error && <div className="mt-3"><Notice tone="bad">{t(`upload.addons.problem.${error}`)}</Notice></div>}
    </Section>
  );
}
