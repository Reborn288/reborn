// A list shown by pages: first, previous, a page to type, next and last. The
// request site answers 40 titles at a time, so a page asks for what it needs.
import { ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight, Loader2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "./ui";

export const PER_PAGE = [25, 50, 100] as const;
const PER_PAGE_KEY = "reborn.requests.perPage";

export function savedPerPage(): number {
  try {
    const n = Number(localStorage.getItem(PER_PAGE_KEY));
    return (PER_PAGE as readonly number[]).includes(n) ? n : PER_PAGE[0];
  } catch {
    return PER_PAGE[0];
  }
}

type Ask<T> = (offset: number) => Promise<{ total: number; items: T[] }>;

/** `count` elements from `start`, asked for in as many parts as it takes. */
export async function slice<T>(ask: Ask<T>, start: number, count: number): Promise<{ total: number; items: T[] }> {
  const first = await ask(start);
  const items = [...first.items];
  let { total } = first;
  let part = first.items;
  while (items.length < count && part.length > 0 && start + items.length < total) {
    const next = await ask(start + items.length);
    part = next.items;
    total = next.total;
    items.push(...part);
  }
  return { total, items: items.slice(0, count) };
}

/** One page of a list. `ask` changes with the filters, which start again at page 1. */
export function usePages<T>(ask: Ask<T>, errorOf: (e: unknown) => string, initial = 1) {
  const [page, setPage] = useState(initial);
  const [perPage, setPerPageState] = useState(savedPerPage);
  const [items, setItems] = useState<T[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const turn = useRef(0);
  const asked = useRef(ask);
  const [filtered, setFiltered] = useState(() => ask);
  if (filtered !== ask) {
    setFiltered(() => ask);
    setPage(1);
  }

  const load = useCallback(async () => {
    // only the last question counts
    const mine = ++turn.current;
    if (asked.current !== ask) {
      asked.current = ask;
      setItems([]);
      setTotal(0);
    }
    setLoading(true);
    try {
      const r = await slice(ask, (page - 1) * perPage, perPage);
      if (mine !== turn.current) return;
      setError(null);
      setTotal(r.total);
      const last = Math.max(1, Math.ceil(r.total / perPage));
      // the list got shorter meanwhile
      if (page > last) setPage(last);
      else setItems(r.items);
    } catch (e) {
      if (mine !== turn.current) return;
      setItems([]);
      setTotal(0);
      setError(errorOf(e));
    } finally {
      if (mine === turn.current) setLoading(false);
    }
  }, [ask, page, perPage, errorOf]);
  useEffect(() => {
    void load();
    return () => { turn.current++; };
  }, [load]);

  const setPerPage = (n: number) => {
    // the same stretch of the list stays in view
    setPage(Math.floor(((page - 1) * perPage) / n) + 1);
    setPerPageState(n);
    try {
      localStorage.setItem(PER_PAGE_KEY, String(n));
    } catch { /* private window: only for now */ }
  };
  return { items, total, page, setPage, perPage, setPerPage, loading, error, setError, load };
}

export function PageNav({ pages: p, label, onMove }: { pages: Omit<ReturnType<typeof usePages<unknown>>, "items">; label: string; onMove?: () => void }) {
  const { t } = useTranslation();
  const last = Math.max(1, Math.ceil(p.total / p.perPage));
  const [text, setText] = useState(String(p.page));
  useEffect(() => setText(String(p.page)), [p.page]);
  const move = (n: number) => {
    const to = Math.min(Math.max(1, Math.trunc(n) || 1), last);
    setText(String(to));
    if (to === p.page) return;
    p.setPage(to);
    onMove?.();
  };
  if (!p.total) return null;
  const from = (p.page - 1) * p.perPage + 1;
  const arrow = "h-8 px-2 text-xs";
  return (
    <nav className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 text-[13px] text-muted" aria-label={t("pages.label")}>
      <span className="flex items-center gap-2">
        {label} · {t("pages.seeing", { from, to: Math.min(from + p.perPage - 1, p.total) })}
        {p.loading && <Loader2 size={14} className="animate-spin" />}
      </span>
      <span className="flex flex-wrap items-center gap-1">
        {last > 1 && (
          <>
            <Button variant="ghost" className={arrow} disabled={p.page === 1} onClick={() => move(1)} aria-label={t("pages.first")} title={t("pages.first")}><ChevronsLeft size={16} /></Button>
            <Button variant="ghost" className={arrow} disabled={p.page === 1} onClick={() => move(p.page - 1)} aria-label={t("pages.prev")}><ChevronLeft size={16} /><span className="hidden sm:inline">{t("pages.prev")}</span></Button>
            <label className="flex items-center gap-1.5 px-1">
              {t("pages.page")}
              <input
                value={text}
                inputMode="numeric"
                title={t("pages.type")}
                onChange={(e) => setText(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter") move(Number(text)); }}
                onBlur={() => setText(String(p.page))}
                className="h-8 w-12 rounded-lg border border-line bg-field text-center text-[13px] text-ink focus:border-violet-500 focus:outline-none"
              />
              {t("pages.of", { n: last })}
            </label>
            <Button variant="ghost" className={arrow} disabled={p.page === last} onClick={() => move(p.page + 1)} aria-label={t("pages.next")}><span className="hidden sm:inline">{t("pages.next")}</span><ChevronRight size={16} /></Button>
            <Button variant="ghost" className={arrow} disabled={p.page === last} onClick={() => move(last)} aria-label={t("pages.last")} title={t("pages.last")}><ChevronsRight size={16} /></Button>
          </>
        )}
        {p.total > PER_PAGE[0] && (
          <select value={p.perPage} aria-label={t("pages.perPage")} title={t("pages.perPage")} onChange={(e) => p.setPerPage(Number(e.target.value))} className="ml-1 h-8 rounded-lg border border-line bg-field px-1 text-[13px] text-ink focus:border-violet-500 focus:outline-none">
            {PER_PAGE.map((n) => <option key={n} value={n}>{t("pages.each", { n })}</option>)}
          </select>
        )}
      </span>
    </nav>
  );
}
