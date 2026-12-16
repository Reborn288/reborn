// Web interface: picks files or folders inside the server's upload folders
// («carpetas de subida»), in place of the desktop app's native dialog. It
// answers `pickPaths` (see ipc.ts); the server checks every path again.
import { ArrowUp, File, Folder, HardDrive } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { formatBytes, fs, serverPickEvent, type FsListing, type ServerPick } from "../lib/ipc";
import { Button, Notice, Sheet } from "./ui";

export default function ServerPicker() {
  const { t } = useTranslation();
  const [pick, setPick] = useState<ServerPick | null>(null);
  const [listing, setListing] = useState<FsListing | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    const on = (e: Event) => {
      e.preventDefault();
      const detail = (e as CustomEvent<ServerPick>).detail;
      setPick((old) => { old?.resolve(null); return detail; });
      setSelected([]);
      open(null);
    };
    window.addEventListener(serverPickEvent, on);
    return () => window.removeEventListener(serverPickEvent, on);
  }, []);

  async function open(path: string | null) {
    setLoading(true);
    setError(null);
    try {
      setListing(await fs.browse(path));
    } catch (e) {
      setError(t(`serverPicker.err.${String(e)}`, { defaultValue: t("serverPicker.err.generic") }));
    } finally {
      setLoading(false);
    }
  }

  function finish(paths: string[] | null) {
    pick?.resolve(paths && paths.length ? paths : null);
    setPick(null);
    setListing(null);
    setSelected([]);
  }

  if (!pick) return null;
  const ext = pick.extensions?.map((e) => `.${e.toLowerCase()}`);
  // folders mode also takes files: everything under the upload folders is fair game
  const choosable = (dir: boolean, name: string) =>
    pick.directory ? true : !dir && (!ext || ext.some((e) => name.toLowerCase().endsWith(e)));
  function toggle(path: string) {
    setSelected((s) => (s.includes(path) ? s.filter((p) => p !== path) : pick!.multiple ? [...s, path] : [path]));
  }
  const atRoots = listing && listing.path === null;
  const noRoots = atRoots && listing.entries.length === 0;

  return (
    <Sheet open onClose={() => finish(null)} title={t(pick.directory ? "serverPicker.titleFolder" : "serverPicker.titleFiles")}
      footer={!noRoots && (
        <div className="flex gap-2">
          {pick.directory && listing?.path && (
            <Button variant="secondary" className="flex-1" onClick={() => finish([listing.path!])}>{t("serverPicker.thisFolder")}</Button>
          )}
          <Button className="flex-1" disabled={!selected.length} onClick={() => finish(selected)}>{t("serverPicker.add", { n: selected.length })}</Button>
        </div>
      )}>
      <div className="space-y-3">
        <p className="text-xs text-muted">{t("serverPicker.hint")}</p>
        {noRoots && <Notice tone="info">{t("serverPicker.noRoots")}</Notice>}
        {error && <Notice tone="bad">{error}</Notice>}
        {listing && !noRoots && (
          <div className="rounded-xl border border-line bg-card">
            <div className="flex items-center gap-2 border-b border-line px-3 py-2 text-xs text-muted">
              <button type="button" className="inline-flex items-center gap-1 font-medium text-violet-700 hover:underline disabled:opacity-40 dark:text-violet-300"
                disabled={atRoots || loading} onClick={() => open(listing.parent)}>
                <ArrowUp size={12} />{t("serverPicker.up")}
              </button>
              <span className="truncate" title={listing.path ?? undefined}>{listing.path ?? t("serverPicker.roots")}</span>
            </div>
            <ul className="max-h-[55vh] divide-y divide-line overflow-auto">
              {listing.entries.length === 0 && <li className="px-3 py-3 text-sm text-muted">{t("serverPicker.empty")}</li>}
              {listing.entries.map((e) => {
                const can = choosable(e.dir, e.name);
                return (
                  <li key={e.path} className="flex items-center gap-3 px-3 py-2 hover:bg-field">
                    <input type="checkbox" className="accent-violet-600 disabled:opacity-30" disabled={!can}
                      checked={selected.includes(e.path)} onChange={() => toggle(e.path)} aria-label={e.name} />
                    {atRoots ? <HardDrive size={15} className="text-muted" /> : e.dir ? <Folder size={15} className="text-violet-500" /> : <File size={15} className="text-muted" />}
                    {e.dir ? (
                      <button type="button" className="min-w-0 flex-1 truncate text-left text-sm hover:underline" onClick={() => open(e.path)} disabled={loading}>{e.name}</button>
                    ) : (
                      <span className={`min-w-0 flex-1 truncate text-sm ${can ? "" : "text-muted"}`}>{e.name}</span>
                    )}
                    {!e.dir && <span className="shrink-0 text-xs text-muted">{formatBytes(e.size)}</span>}
                  </li>
                );
              })}
            </ul>
            {listing.truncated && <p className="border-t border-line px-3 py-2 text-xs text-muted">{t("serverPicker.truncated")}</p>}
          </div>
        )}
      </div>
    </Sheet>
  );
}
