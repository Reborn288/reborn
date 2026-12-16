// «Subir» → Telegram: search every chat, group and channel of the linked
// account and add the chosen files to the list (read from Telegram while
// uploading, never saved to disk).
import { Search, Send } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { formatBytes, telegram, type TgFileRef, type TgFound } from "../lib/ipc";
import { Button, Input, Notice, Sheet } from "./ui";
import { useTelegramError } from "./TelegramSettings";

const keyOf = (f: TgFileRef) => `${f.peer.kind}${f.peer.id}:${f.msg_id}`;

export default function TelegramSearch({ open, onClose, onAdd, onSettings }: {
  open: boolean;
  onClose: () => void;
  /** Adds the chosen files; resolves once they are listed. */
  onAdd: (files: TgFileRef[]) => Promise<void>;
  onSettings: () => void;
}) {
  const { t, i18n } = useTranslation();
  const tgError = useTelegramError();
  const [linked, setLinked] = useState<boolean | null>(null);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<TgFound[]>([]);
  const [next, setNext] = useState<string | null>(null);
  const [searched, setSearched] = useState(false);
  const [selected, setSelected] = useState<Map<string, TgFileRef>>(new Map());
  const [busy, setBusy] = useState<"search" | "more" | "add" | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    telegram.status().then((s) => setLinked(s.linked)).catch(() => setLinked(false));
  }, [open]);

  async function search(more = false) {
    if (!query.trim()) return;
    setBusy(more ? "more" : "search");
    setError(null);
    try {
      const page = await telegram.search(query.trim(), more ? next : null);
      setResults((r) => (more ? [...r, ...page.results] : page.results));
      setNext(page.next);
      setSearched(true);
      if (!more) setSelected(new Map());
    } catch (e) {
      setError(tgError(e));
    } finally {
      setBusy(null);
    }
  }

  function toggle(f: TgFileRef) {
    setSelected((s) => {
      const n = new Map(s);
      const k = keyOf(f);
      if (n.has(k)) n.delete(k);
      else n.set(k, f);
      return n;
    });
  }

  async function add() {
    setBusy("add");
    setError(null);
    try {
      await onAdd([...selected.values()]);
      setSelected(new Map());
      onClose();
    } catch (e) {
      setError(tgError(e));
    } finally {
      setBusy(null);
    }
  }

  const date = useMemo(() => new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium" }), [i18n.language]);

  return (
    <Sheet open={open} onClose={onClose} title={t("telegram.search.title")}
      footer={selected.size > 0 && (
        <Button className="w-full" icon={<Send size={14} />} onClick={add} loading={busy === "add"}>{t("telegram.search.add", { n: selected.size })}</Button>
      )}>
      {linked === false ? (
        <Notice tone="info" action={<Button variant="secondary" onClick={() => { onClose(); onSettings(); }}>{t("telegram.search.goSettings")}</Button>}>
          {t("telegram.search.notLinked")}
        </Notice>
      ) : (
        <div className="space-y-3">
          <form className="flex gap-2" onSubmit={(e) => { e.preventDefault(); search(); }}>
            <Input autoFocus value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t("telegram.search.placeholder")} aria-label={t("telegram.search.placeholder")} />
            <Button type="submit" icon={<Search size={14} />} loading={busy === "search"} disabled={!query.trim() || !!busy}>{t("telegram.search.go")}</Button>
          </form>
          <p className="text-xs text-muted">{t("telegram.search.hint")}</p>
          {error && <Notice tone="bad">{error}</Notice>}
          {searched && results.length === 0 && !error && <p className="text-sm text-muted">{t("telegram.search.none")}</p>}
          {results.length > 0 && (
            <ul className="divide-y divide-line rounded-xl border border-line bg-card">
              {results.map((r) => {
                const k = keyOf(r.file);
                return (
                  <li key={k}>
                    <label className="flex cursor-pointer items-start gap-3 px-3 py-2.5 hover:bg-field">
                      <input type="checkbox" className="mt-1 accent-violet-600" checked={selected.has(k)} onChange={() => toggle(r.file)} />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-sm font-medium" title={r.file.name}>{r.file.name}</span>
                        <span className="block truncate text-xs text-muted">
                          {[formatBytes(r.file.size), r.chat, date.format(new Date(r.date * 1000))].filter(Boolean).join(" · ")}
                        </span>
                        {r.caption && r.caption !== r.file.name && <span className="block truncate text-xs text-muted/80" title={r.caption}>{r.caption}</span>}
                      </span>
                    </label>
                  </li>
                );
              })}
            </ul>
          )}
          {next && (
            <Button variant="secondary" className="w-full" onClick={() => search(true)} loading={busy === "more"} disabled={!!busy}>{t("telegram.search.more")}</Button>
          )}
        </div>
      )}
    </Sheet>
  );
}
