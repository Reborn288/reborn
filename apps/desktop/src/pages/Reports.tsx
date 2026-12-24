// «Reportes» (inside «Peticiones»): what does not work in Reborn. Anyone
// searches Reborn's catalog through the request site, picks the version that
// fails and says why (or reports something with no title); the same version
// and reason adds «a mí también». Uploaders review a report (it is theirs
// until they let it go), resolve or dismiss it with an answer everyone sees.
import { CheckCircle2, FileWarning, Hand, RefreshCw, Search, ThumbsUp, Undo2, X, XCircle } from "lucide-react";
import { type ReactElement, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { Button, Notice } from "../components/ui";
import { REPORT_REASONS, reports, type CatalogRelease, type ReportItem, type ReportQuery, type ReportReason, type ReportStatus } from "../lib/ipc";
import { cx } from "./MediaRenamer";
import { useRequestsError } from "./Requests";

type Show = NonNullable<ReportQuery["status"]>;
type Kind = "" | "movie" | "series";
/** A version from the catalog, or `untitled` for a report with no title. */
type Picked = CatalogRelease | "untitled";

const statusTone: Record<ReportStatus, string> = {
  open: "bg-amber-50 text-amber-700 ring-amber-200 dark:bg-amber-950/40 dark:text-amber-300 dark:ring-amber-900/60",
  in_review: "bg-violet-50 text-violet-700 ring-violet-200 dark:bg-violet-950/40 dark:text-violet-300 dark:ring-violet-900/60",
  resolved: "bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:ring-emerald-900/60",
  dismissed: "bg-red-50 text-red-700 ring-red-200 dark:bg-red-950/40 dark:text-red-300 dark:ring-red-900/60",
};
const ACTIVE = new Set<ReportStatus>(["open", "in_review"]);
const field = "rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none";
const pad = (n: number) => String(n).padStart(2, "0");

function size(b: number): string | null {
  if (!b) return null;
  const gb = b / 1024 ** 3;
  return gb >= 1 ? `${gb.toLocaleString(undefined, { maximumFractionDigits: 1 })} GB` : `${Math.round(b / 1024 ** 2)} MB`;
}

/** «Película», «S02E03», «Temporada 2 completa». */
function scope(x: { kind?: string | null; type?: string | null; season: number | null; episode: number | null }, t: TFunction): string {
  const kind = x.kind ?? x.type;
  if (!kind) return t("requests.reports.noTitle");
  if (kind === "movie") return t("requests.reports.film");
  if (x.season === null) return t("requests.reports.series");
  if (x.episode === null) return t("requests.reports.seasonPack", { s: x.season });
  return `S${pad(x.season)}E${pad(x.episode)}`;
}

/** Title, scope, quality, languages and size of a version, on one line. */
function facts(v: CatalogRelease, t: TFunction): string {
  return [v.show ? `${v.show}${v.year ? ` (${v.year})` : ""}` : null, scope(v, t), v.resolution, v.language, size(v.size)].filter(Boolean).join(" · ");
}

export default function Reports({ me }: { me: string | null }) {
  const { t } = useTranslation();
  const errorOf = useRequestsError();
  const [show, setShow] = useState<Show>("active");
  const [kind, setKind] = useState<Kind>("");
  const [text, setText] = useState("");
  const [q, setQ] = useState("");
  const [items, setItems] = useState<ReportItem[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);

  useEffect(() => {
    const h = setTimeout(() => setQ(text.trim()), 350);
    return () => clearTimeout(h);
  }, [text]);

  const query = useCallback((offset: number): ReportQuery => ({ status: show, kind: kind || undefined, q: q || undefined, offset }), [show, kind, q]);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const page = await reports.list(query(0));
      setItems(page.items);
      setTotal(page.total);
      setError(null);
    } catch (e) {
      setItems([]);
      setTotal(0);
      setError(errorOf(e));
    } finally {
      setLoading(false);
    }
  }, [query, errorOf]);

  useEffect(() => {
    load();
  }, [load]);

  async function more() {
    setLoading(true);
    try {
      const page = await reports.list(query(items.length));
      setItems((old) => [...old, ...page.items.filter((x) => !old.some((o) => o.id === x.id))]);
      setTotal(page.total);
    } catch (e) {
      setError(errorOf(e));
    } finally {
      setLoading(false);
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <p className="text-[13px] text-muted">{t("requests.reports.subtitle")}</p>
      <NewReportCard
        me={me}
        onSent={(msg) => {
          setInfo(msg);
          setError(null);
          load();
        }}
      />

      {error && <Notice tone="bad">{error}</Notice>}
      {info && <Notice tone="good">{info}</Notice>}

      <div className="flex flex-wrap items-center gap-2 rounded-2xl border border-line bg-card p-3 shadow-card">
        <div className="flex rounded-xl bg-field p-0.5" role="tablist">
          {(["active", "resolved", "dismissed"] as Show[]).map((s) => (
            <button
              key={s}
              type="button"
              role="tab"
              aria-selected={show === s}
              onClick={() => setShow(s)}
              className={cx("rounded-lg px-3 py-1.5 text-[13px] font-medium", show === s ? "bg-card text-ink shadow-sm" : "text-muted hover:text-ink")}
            >
              {t(`requests.reports.show.${s}`)}
            </button>
          ))}
        </div>
        <select value={kind} onChange={(e) => setKind(e.target.value as Kind)} aria-label={t("requests.all")} className={cx(field, "h-10 px-2")}>
          <option value="">{t("requests.all")}</option>
          <option value="movie">{t("requests.movies")}</option>
          <option value="series">{t("requests.series")}</option>
        </select>
        <label className="relative min-w-48 flex-1">
          <Search size={15} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
          <input
            value={text}
            onChange={(e) => setText(e.target.value)}
            placeholder={t("requests.reports.filter")}
            aria-label={t("requests.reports.filter")}
            className={cx(field, "h-10 w-full pl-9")}
          />
        </label>
        <Button variant="ghost" icon={<RefreshCw size={16} />} loading={loading} onClick={load} aria-label={t("requests.refresh")} title={t("requests.refresh")} />
      </div>

      <div className="rounded-2xl border border-line bg-card shadow-card">
        {items.length === 0 ? (
          <p className="px-4 py-8 text-center text-sm text-muted">{loading ? "…" : t("requests.reports.empty")}</p>
        ) : (
          <ul className="divide-y divide-line">
            {items.map((r) => (
              <ReportRow
                key={r.id}
                r={r}
                me={me}
                onChanged={load}
                onError={(e) => setError(e)}
                onInfo={(m) => setInfo(m)}
              />
            ))}
          </ul>
        )}
        {items.length < total && (
          <div className="border-t border-line px-4 py-3 text-center">
            <Button variant="ghost" className="h-8 px-3 text-xs" loading={loading} onClick={more}>
              {t("requests.more")} · {t("requests.reports.total", { n: total })}
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}

/** Search the catalog, pick a version (or none) and send the report. */
function NewReportCard({ me, onSent }: { me: string | null; onSent: (msg: string) => void }) {
  const { t } = useTranslation();
  const errorOf = useRequestsError();
  const [kind, setKind] = useState<Kind>("");
  const [text, setText] = useState("");
  const [results, setResults] = useState<CatalogRelease[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [picked, setPicked] = useState<Picked | null>(null);
  const [reason, setReason] = useState<ReportReason>("unavailable");
  const [subject, setSubject] = useState("");
  const [detail, setDetail] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const seq = useRef(0);

  // the catalog is searched once typing stops
  useEffect(() => {
    const q = text.trim();
    const mine = ++seq.current;
    if (q.length < 2) {
      setResults(null);
      return;
    }
    const h = setTimeout(async () => {
      setSearching(true);
      try {
        const r = await reports.catalog(q, kind || undefined);
        if (mine === seq.current) {
          setResults(r.items.slice(0, 30));
          setError(null);
        }
      } catch (e) {
        if (mine === seq.current) {
          setResults(null);
          setError(errorOf(e));
        }
      } finally {
        if (mine === seq.current) setSearching(false);
      }
    }, 400);
    return () => clearTimeout(h);
  }, [text, kind, errorOf]);

  const untitled = picked === "untitled";
  const needsDetail = untitled || reason === "other";

  async function send() {
    if (!picked) return;
    if (needsDetail && !detail.trim()) return setError(t("requests.error.requests_invalid"));
    setBusy(true);
    try {
      const nick = me ?? undefined;
      const r = await reports.send(
        picked === "untitled"
          ? { untitled: true, subject: subject.trim() || undefined, reason, detail: detail.trim(), nick }
          : { release_id: picked.id, reason, detail: detail.trim() || undefined, nick },
      );
      onSent(r.created ? t("requests.reports.sent") : r.counted ? t("requests.reports.added") : t("requests.reports.repeated"));
      setPicked(null);
      setDetail("");
      setSubject("");
      setText("");
      setError(null);
    } catch (e) {
      setError(errorOf(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="flex flex-col gap-3 rounded-2xl border border-line bg-card p-4 shadow-card">
      <div className="flex items-center gap-2 text-[15px] font-semibold">
        <FileWarning size={17} className="text-violet-600" />
        {t("requests.reports.newTitle")}
      </div>
      {!picked && (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <select value={kind} onChange={(e) => setKind(e.target.value as Kind)} aria-label={t("requests.all")} className={cx(field, "h-10 px-2")}>
              <option value="">{t("requests.all")}</option>
              <option value="movie">{t("requests.movies")}</option>
              <option value="series">{t("requests.series")}</option>
            </select>
            <label className="relative min-w-60 flex-1">
              <Search size={15} className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-muted" />
              <input
                value={text}
                onChange={(e) => setText(e.target.value)}
                placeholder={t("requests.reports.catalogSearch")}
                aria-label={t("requests.reports.catalogSearch")}
                className={cx(field, "h-10 w-full pl-9")}
              />
            </label>
          </div>
          {searching && <p className="text-[13px] text-muted">…</p>}
          {results && !searching && (
            results.length === 0 ? (
              <p className="text-[13px] text-muted">{t("requests.reports.noResults")}</p>
            ) : (
              <ul className="max-h-80 divide-y divide-line overflow-y-auto rounded-xl border border-line">
                {results.map((v) => (
                  <li key={v.id}>
                    <button type="button" onClick={() => setPicked(v)} className="flex w-full flex-col items-start gap-0.5 px-3 py-2 text-left hover:bg-field">
                      <span className="font-mono text-[12px] break-all text-ink">{v.name}</span>
                      <span className="text-[12px] text-muted">{facts(v, t)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )
          )}
          <div>
            <Button variant="ghost" className="h-8 px-3 text-xs" onClick={() => setPicked("untitled")}>
              {t("requests.reports.untitled")}
            </Button>
          </div>
        </>
      )}

      {picked && (
        <div className="flex flex-col gap-3 rounded-xl border border-line bg-field/60 p-3">
          <div className="flex items-start gap-2">
            <div className="min-w-0 flex-1">
              <div className="text-sm font-semibold">{untitled ? t("requests.reports.untitledTitle") : (picked.show ?? picked.name)}</div>
              <div className="text-[12px] text-muted">{untitled ? t("requests.reports.untitledHint") : facts(picked, t)}</div>
              {!untitled && <div className="mt-0.5 font-mono text-[12px] break-all text-muted">{picked.name}</div>}
            </div>
            <Button variant="ghost" icon={<X size={15} />} onClick={() => setPicked(null)} aria-label={t("requests.reports.cancel")} title={t("requests.reports.cancel")} />
          </div>
          {untitled && (
            <label className="flex flex-col gap-1 text-[13px] text-muted">
              {t("requests.reports.subject")}
              <input value={subject} maxLength={200} onChange={(e) => setSubject(e.target.value)} className={cx(field, "h-10")} />
            </label>
          )}
          <label className="flex max-w-sm flex-col gap-1 text-[13px] text-muted">
            {t("requests.reports.reason")}
            <select value={reason} onChange={(e) => setReason(e.target.value as ReportReason)} className={cx(field, "h-10 px-2")}>
              {REPORT_REASONS.map((r) => (
                <option key={r} value={r}>
                  {t(`requests.reports.reasons.${r}`)}
                </option>
              ))}
            </select>
          </label>
          <label className="flex flex-col gap-1 text-[13px] text-muted">
            <span>
              {t("requests.reports.detail")} {needsDetail ? t("requests.reports.required") : t("requests.reports.optional")}
            </span>
            <textarea value={detail} maxLength={500} rows={3} onChange={(e) => setDetail(e.target.value)} className={cx(field, "py-2")} />
          </label>
          <div>
            <Button loading={busy} onClick={send}>
              {t("requests.reports.send")}
            </Button>
          </div>
        </div>
      )}
      {error && <Notice tone="bad">{error}</Notice>}
    </div>
  );
}

const ACTIONS: { status: ReportStatus; icon: ReactElement; variant: "secondary" | "ghost" }[] = [
  { status: "in_review", icon: <Hand size={14} />, variant: "secondary" },
  { status: "resolved", icon: <CheckCircle2 size={14} />, variant: "ghost" },
  { status: "dismissed", icon: <XCircle size={14} />, variant: "ghost" },
  { status: "open", icon: <Undo2 size={14} />, variant: "ghost" },
];

function ReportRow({ r, me, onChanged, onError, onInfo }: { r: ReportItem; me: string | null; onChanged: () => void; onError: (e: string) => void; onInfo: (m: string) => void }) {
  const { t } = useTranslation();
  const errorOf = useRequestsError();
  const [busy, setBusy] = useState<string | null>(null);
  const [votes, setVotes] = useState(r.votes);
  /** Resolving or dismissing: the answer is written first. */
  const [closing, setClosing] = useState<"resolved" | "dismissed" | null>(null);
  const [note, setNote] = useState(r.note ?? "");
  const canChange = !!me && !(r.status === "in_review" && !r.mine);
  const active = ACTIVE.has(r.status);

  async function act(status: ReportStatus, withNote?: string) {
    setBusy(status);
    try {
      await reports.setStatus(r.id, status, withNote);
      setClosing(null);
      onChanged();
    } catch (e) {
      onError(errorOf(e));
    } finally {
      setBusy(null);
    }
  }

  async function meToo() {
    setBusy("vote");
    try {
      const o = await reports.vote(r.id);
      setVotes(o.report.votes);
      onInfo(o.counted ? t("requests.reports.meTooDone") : t("requests.reports.repeated"));
    } catch (e) {
      onError(errorOf(e));
    } finally {
      setBusy(null);
    }
  }

  const who = [
    r.nick ? t("requests.reports.by", { who: r.nick }) : null,
    r.handled_by && r.status !== "open"
      ? r.status === "in_review"
        ? t("requests.reports.reviewing", { who: r.mine ? (me ?? r.handled_by) : r.handled_by })
        : t("requests.reports.handled", { status: t(`requests.reports.status.${r.status}`).toLowerCase(), who: r.handled_by })
      : null,
    new Date(r.created_at * 1000).toLocaleDateString(),
  ].filter(Boolean);

  return (
    <li className="flex gap-3 px-4 py-3">
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex flex-wrap items-baseline gap-x-2">
          <span className="text-sm font-semibold">{r.title ?? (r.tmdb_id ? `TMDB ${r.tmdb_id}` : t("requests.reports.noTitle"))}</span>
          {r.year && <span className="text-[12px] text-muted">({r.year})</span>}
        </div>
        <div className="text-[13px]">
          <span className="font-medium">{t(`requests.reports.reasons.${r.reason}`)}</span>
          <span className="text-muted"> · {scope(r, t)}</span>
        </div>
        {r.release && <div className="font-mono text-[12px] break-all text-muted">{r.release}</div>}
        {r.detail && <div className="text-[13px] whitespace-pre-wrap">{r.detail}</div>}
        {r.note && <div className="border-l-2 border-line pl-2 text-[13px]">{t("requests.reports.answer", { note: r.note })}</div>}
        <div className="text-[12px] text-muted">{who.join(" · ")}</div>
        {canChange && !closing && (
          <div className="mt-1 flex flex-wrap gap-1.5">
            {ACTIONS.filter((a) => a.status !== r.status).map((a) => (
              <Button
                key={a.status}
                variant={a.variant}
                className="h-8 px-3 text-xs"
                icon={a.icon}
                loading={busy === a.status}
                disabled={busy !== null}
                onClick={() => (a.status === "resolved" || a.status === "dismissed" ? setClosing(a.status) : act(a.status))}
              >
                {a.status === "open" && !active ? t("requests.reports.reopen") : t(`requests.reports.act.${a.status}`)}
              </Button>
            ))}
          </div>
        )}
        {closing && (
          <div className="mt-1 flex flex-wrap items-center gap-2">
            <input
              autoFocus
              value={note}
              maxLength={300}
              onChange={(e) => setNote(e.target.value)}
              placeholder={t(`requests.reports.notePlaceholder.${closing}`)}
              className={cx(field, "h-9 min-w-64 flex-1")}
            />
            <Button className="h-9 px-3 text-xs" loading={busy === closing} onClick={() => act(closing, note.trim())}>
              {t("requests.reports.confirm")} · {t(`requests.reports.act.${closing}`)}
            </Button>
            <Button variant="ghost" className="h-9 px-3 text-xs" onClick={() => setClosing(null)}>
              {t("requests.reports.cancel")}
            </Button>
          </div>
        )}
      </div>
      <div className="flex shrink-0 flex-col items-end gap-2">
        <span className={cx("inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-medium ring-1", statusTone[r.status])}>{t(`requests.reports.status.${r.status}`)}</span>
        {active ? (
          <Button variant="secondary" className="h-7 px-2 text-xs" icon={<ThumbsUp size={13} />} loading={busy === "vote"} disabled={busy !== null} onClick={meToo}>
            {t("requests.reports.meToo", { n: votes })}
          </Button>
        ) : (
          <span className="text-[12px] text-muted">+{votes}</span>
        )}
      </div>
    </li>
  );
}
