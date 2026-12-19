import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "../components/ui";
import { formatBytes, uploads, type CatalogIdentity, type CatalogVersion, type CatalogVersions, type LocalUpload, type PublicationReview } from "../lib/ipc";

// Limits of the respective worker endpoints. Use smaller catalogue batches so
// a large selection gives the coordinator bounded requests and responses.
const CATALOG_BATCH = 32;
const HISTORY_BATCH = 100;
const REVIEW_REFRESH_MS = 30_000;

export type CatalogCheck = { status: "found"; page: CatalogVersions }
  | { status: "checking" | "unsupported" | "error" | "identify" | "offline" };

function batches<T>(items: T[], size: number): T[][] {
  const result: T[][] = [];
  for (let offset = 0; offset < items.length; offset += size) result.push(items.slice(offset, offset + size));
  return result;
}

export function catalogKey(identity: CatalogIdentity | undefined): string | null {
  if (!identity) return null;
  if (identity.kind === "movie" ? !identity.tmdb_id : (
    (!identity.tmdb_id && !identity.tvdb_id) || identity.season === null || identity.season > 1000
    || !identity.episodes.length || identity.episodes.length > 256 || identity.episodes.some((episode) => episode > 10000)
  )) return null;
  return JSON.stringify(identity);
}

export function catalogResult(identity: CatalogIdentity | undefined, checks: Map<string, CatalogCheck> | null, joined: boolean): CatalogCheck {
  if (!joined) return { status: "offline" };
  const key = catalogKey(identity);
  if (!key) return { status: "identify" };
  return checks?.get(key) ?? { status: "checking" };
}

async function lookupBatch(keys: string[], offset = 0): Promise<[string, CatalogCheck][]> {
  try {
    const response = await uploads.catalogVersions(keys.map((key) => JSON.parse(key) as CatalogIdentity), offset);
    if (!response) return keys.map((key) => [key, { status: "unsupported" }]);
    if (response.results.length !== keys.length) throw new Error("catalogue response length");
    return keys.map((key, index) => [key, { status: "found", page: response.results[index] }]);
  } catch {
    return keys.map((key) => [key, { status: "error" }]);
  }
}

export async function fetchCatalog(identities: (CatalogIdentity | undefined)[]): Promise<Map<string, CatalogCheck>> {
  const keys = [...new Set(identities.map(catalogKey).filter((key) => key !== null))];
  const checks = new Map<string, CatalogCheck>();
  for (const batch of batches(keys, CATALOG_BATCH)) {
    const result = await lookupBatch(batch);
    for (const [key, value] of result) checks.set(key, value);
    if (result.every(([, value]) => value.status === "unsupported")) {
      for (const key of keys) if (!checks.has(key)) checks.set(key, { status: "unsupported" });
      break;
    }
  }
  return checks;
}

export function useCatalog(identities: (CatalogIdentity | undefined)[], scope: string) {
  const identitiesKey = JSON.stringify([...new Set(identities.map(catalogKey).filter((key) => key !== null))].sort());
  const [results, setResults] = useState<{ scope: string; checks: Map<string, CatalogCheck> }>();
  useEffect(() => {
    if (!scope) return;
    let alive = true;
    const keys: string[] = JSON.parse(identitiesKey);
    const requested = new Set(keys);
    setResults((previous) => ({
      scope,
      checks: new Map(previous?.scope === scope ? [...previous.checks].filter(([key]) => requested.has(key)) : []),
    }));
    async function check() {
      for (const batch of batches(keys, CATALOG_BATCH)) {
        const page = await lookupBatch(batch);
        if (!alive) return;
        const unsupported = page.every(([, result]) => result.status === "unsupported");
        setResults((previous) => {
          const checks = new Map(previous?.scope === scope ? previous.checks : []);
          for (const [key, result] of page) checks.set(key, result);
          if (unsupported) for (const key of keys) checks.set(key, { status: "unsupported" });
          return { scope, checks };
        });
        if (unsupported) return;
      }
    }
    void check();
    return () => { alive = false; };
  }, [scope, identitiesKey]);
  return results?.scope === scope ? results.checks : null;
}

export function ReviewLabel({ publication }: { publication: PublicationReview }) {
  const { t } = useTranslation();
  const status = publication.unavailable ? "unavailable"
    : publication.visible_in_api ? (publication.verified ? "visibleVerified" : "visiblePending")
    : !publication.identification_confirmed ? (publication.verified ? "verifiedPendingIdentity" : "pendingIdentity")
    : "pendingVerification";
  const color = publication.unavailable ? "text-red-700 dark:text-red-300"
    : publication.visible_in_api && publication.verified ? "text-emerald-700 dark:text-emerald-300"
    : "text-amber-700 dark:text-amber-300";
  return <span className={color}>{t(`upload.review.${status}`)}</span>;
}

/** One catalogue version (NZB) in full; `children` adds actions under it («Catálogo»). */
export function VersionDetails({ version, identity, className, children }: { version: CatalogVersion; identity?: CatalogIdentity; className?: string; children?: ReactNode }) {
  const { t, i18n } = useTranslation();
  const info = version.media_info;
  const videoQualities = [version.resolution, version.quality_extra || (version.resolution ? null : version.quality), version.edition, version.hdr, version.video];
  const technical = [...new Set(videoQualities.filter(Boolean))];
  const audio = info?.audio.filter((track) => track.codec || track.language || track.channels > 0) ?? [];
  const audioSummary = [version.audio, version.audio_codecs, version.audio_channels].filter(Boolean).join(" · ");
  const subtitles = info?.subtitles.filter((track) => track.language).map((track) => `${track.language}${track.forced ? ` (${t("upload.catalog.forced")})` : ""}`).join(", ") || version.subtitles;
  const covered = identity?.episodes.filter((ep) => version.episodes.includes(ep)) ?? [];
  const date = version.published_at > 0 ? new Date(version.published_at * 1000).toLocaleDateString(i18n.language) : null;
  const duration = info?.duration_secs ? (info.duration_secs < 60
    ? t("upload.catalog.seconds", { seconds: info.duration_secs })
    : t("upload.catalog.minutes", { minutes: Math.round(info.duration_secs / 60) })) : null;
  return (
    <li className={`space-y-0.5 border-t border-line py-2 first:border-t-0 ${className ?? ""}`}>
      {version.title && <p className="font-medium text-ink">{version.title}{version.year ? ` (${version.year})` : ""}</p>}
      <p className="font-medium text-ink">{technical.join(" · ") || t("upload.catalog.unknownQuality")}</p>
      {version.season !== null && <p>{t("upload.catalog.episodes", { season: version.season, episodes: version.episodes.join(", ") || "?" })}</p>}
      {!!covered.length && covered.length < (identity?.episodes.length ?? 0) && <p>{t("upload.catalog.partial", { episodes: covered.join(", ") })}</p>}
      {audioSummary && <p>{t("upload.catalog.audio", { details: audioSummary })}</p>}
      {!!audio.length && <p>{t("upload.catalog.tracks", { details: audio.map((track) => [track.language, track.codec, track.channels > 0 ? `${track.channels}ch` : ""].filter(Boolean).join(" ")).join(" · ") })}</p>}
      {subtitles && <p>{t("upload.catalog.subtitles", { subtitles })}</p>}
      <p>{[
        version.size_bytes > 0 ? formatBytes(version.size_bytes) : null,
        info?.width && info.height ? `${info.width}×${info.height}` : null,
        info?.container_ext || null,
        duration,
        date,
      ].filter(Boolean).join(" · ")}</p>
      <p><ReviewLabel publication={version.publication} /></p>
      {children}
    </li>
  );
}

export function CatalogDetails({ identity, check, expanded = false }: { identity?: CatalogIdentity; check: CatalogCheck; expanded?: boolean }) {
  const { t } = useTranslation();
  const [loaded, setLoaded] = useState<{ base: CatalogVersions; page: CatalogVersions }>();
  const [moreStatus, setMoreStatus] = useState<"loading" | "error" | null>(null);
  if (check.status === "offline") return null;
  if (check.status !== "found") return <p className="mt-1 text-xs text-muted" role={expanded ? "status" : undefined}>{t(`upload.catalog.${check.status}`)}</p>;
  const base = check.page;
  const extra = loaded?.base === base ? loaded.page : undefined;
  const versions = [...base.versions, ...(extra?.versions ?? [])];
  const hasMore = extra?.has_more ?? base.has_more;
  if (!versions.length) return <p className="mt-1 text-xs text-muted">{t("upload.catalog.empty")}</p>;
  const qualities = [...new Set(base.versions.map((version) =>
    [version.resolution, version.quality_extra || (version.resolution ? null : version.quality)].filter(Boolean).join(" "),
  ).filter(Boolean))].slice(0, 3);
  async function loadMore() {
    const key = catalogKey(identity);
    if (!key) return;
    setMoreStatus("loading");
    const [[, result]] = await lookupBatch([key], versions.length);
    if (result.status === "found") {
      setLoaded({ base, page: { versions: [...(extra?.versions ?? []), ...result.page.versions], has_more: result.page.has_more } });
      setMoreStatus(null);
    } else setMoreStatus("error");
  }
  return (
    <details open={expanded || undefined} className="mt-2 rounded-lg border border-amber-300/60 bg-field px-2.5 py-1.5 text-xs text-muted dark:border-amber-900">
      <summary className="cursor-pointer font-medium text-amber-800 dark:text-amber-300">
        {t(hasMore ? "upload.catalog.foundMore" : "upload.catalog.found", { count: versions.length })}
        {qualities.length > 0 && <span className="font-normal">{` · ${qualities.join(", ")}`}</span>}
      </summary>
      <ul className="mt-1">{versions.map((version, index) => <VersionDetails key={index} version={version} identity={identity} />)}</ul>
      {hasMore && <Button variant="secondary" className="h-7 px-2 text-xs" disabled={moreStatus === "loading"} onClick={() => void loadMore()}>
        {t(moreStatus === "error" ? "upload.catalog.retry" : "upload.catalog.more")}
      </Button>}
    </details>
  );
}

interface HistoryReview {
  publication?: PublicationReview;
  checkedAt?: number;
  status: "ready" | "unsupported" | "error";
}

export function usePublicationReviews(list: LocalUpload[], scope: string) {
  const idsKey = JSON.stringify(list.filter((upload) => upload.state === "done" && upload.coordinator === "submitted").map(({ id }) => id).sort());
  const [cache, setCache] = useState<{ scope: string; rows: Map<string, HistoryReview> }>();
  useEffect(() => {
    if (!scope) return;
    const ids: string[] = JSON.parse(idsKey);
    if (!ids.length) return;
    let alive = true;
    let pending = false;
    async function refresh() {
      if (pending || document.hidden) return;
      pending = true;
      try {
        for (const group of batches(ids, HISTORY_BATCH)) {
          const response = await uploads.publicationStatus(group).catch(() => undefined);
          if (!alive) return;
          const checkedAt = Date.now();
          const matches = new Map(response?.publications.map(({ job_id, publication }) => [job_id, publication]));
          setCache((previous) => {
            const rows = new Map(previous?.scope === scope ? previous.rows : []);
            for (const id of rows.keys()) if (!ids.includes(id)) rows.delete(id);
            for (const id of group) {
              if (response === undefined) rows.set(id, { ...rows.get(id), status: "error" });
              else if (response === null) rows.set(id, { ...rows.get(id), status: "unsupported" });
              else rows.set(id, { publication: matches.get(id), checkedAt, status: "ready" });
            }
            return { scope, rows };
          });
        }
      } finally { pending = false; }
    }
    void refresh();
    const timer = window.setInterval(refresh, REVIEW_REFRESH_MS);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      alive = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [scope, idsKey]);
  return cache?.scope === scope ? cache.rows : undefined;
}

export function HistoryReviewLabel({ result, joined }: { result?: HistoryReview; joined: boolean }) {
  const { t, i18n } = useTranslation();
  if (!result?.publication) {
    const key = !joined ? "unknown" : !result ? "loading" : result.status === "ready" ? "unknown" : result.status;
    return <p className="text-xs text-muted">{t(`upload.review.${key}`)}</p>;
  }
  return (
    <p className="text-xs">
      <ReviewLabel publication={result.publication} />
      {result.status !== "ready" && result.checkedAt && <span className="text-muted">{t("upload.review.lastChecked", { time: new Date(result.checkedAt).toLocaleString(i18n.language) })}</span>}
    </p>
  );
}
