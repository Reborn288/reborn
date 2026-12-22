// The left menu: the pages, the update button, the settings and who you are.
// On a narrow window only the icons show.
import { LayoutGrid, House, LogOut, MessageSquare, Settings2, Upload as UploadIcon } from "lucide-react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import logo from "../assets/logo.png";
import type { Overview } from "../lib/ipc";
import UpdateButton from "./UpdateButton";

export type Page = "collaborate" | "upload" | "catalog" | "requests" | "renamer" | "settings";

export default function Sidebar({ page, onPage, ov, nick, onRecheck, onLogout }: {
  page: Page;
  onPage: (p: Page) => void;
  ov: Overview;
  nick: string | null;
  onRecheck: () => void;
  onLogout: (() => void) | null;
}) {
  const { t } = useTranslation();
  const item = (key: Page, icon: ReactNode, label: string, active = page === key) => (
    <button
      key={key}
      type="button"
      title={label}
      aria-current={active ? "page" : undefined}
      onClick={() => onPage(key)}
      className={
        "flex h-11 w-full items-center justify-center gap-3 rounded-xl px-3 text-sm font-semibold transition-colors md:justify-start " +
        (active ? "bg-violet-500/15 text-ink [&>svg]:text-violet-400" : "text-muted hover:bg-field hover:text-ink")
      }
    >
      {icon}
      <span className="max-md:sr-only">{label}</span>
    </button>
  );
  return (
    <aside className="flex h-screen w-16 shrink-0 flex-col gap-1.5 border-r border-line bg-side px-2 py-4 md:w-52 md:px-3">
      <div className="mb-4 flex items-center justify-center gap-2.5 md:justify-start md:px-2">
        <img src={logo} width={36} height={36} alt="" className="rounded-[28%] bg-white object-cover" />
        <span className="text-lg font-bold tracking-tight max-md:sr-only">Reborn</span>
      </div>
      <nav className="space-y-1.5">
        {item("collaborate", <House size={18} />, t("nav.home"))}
        {/* the renamer is opened from «Subir» */}
        {item("upload", <UploadIcon size={18} />, t("renamer.tabs.upload"), page === "upload" || page === "renamer")}
        {item("catalog", <LayoutGrid size={18} />, t("renamer.tabs.catalog"))}
        {item("requests", <MessageSquare size={18} />, t("renamer.tabs.requests"))}
      </nav>
      <div className="mt-auto space-y-1.5">
        <div className="flex justify-center md:justify-start md:px-2 max-md:[&_button]:gap-1 max-md:[&_button]:px-1 max-md:[&_button]:text-[10px] max-md:[&_svg]:hidden">
          <UpdateButton status={ov.update_status} version={ov.app_version} onUpdated={onRecheck} />
        </div>
        {item("settings", <Settings2 size={18} />, t("settings.title"))}
        {onLogout && (
          <button type="button" title={t("web.logout")} onClick={onLogout} className="flex h-10 w-full items-center justify-center gap-3 rounded-xl px-3 text-sm font-medium text-muted hover:bg-field hover:text-ink md:justify-start">
            <LogOut size={18} />
            <span className="max-md:sr-only">{t("web.logout")}</span>
          </button>
        )}
        {nick && (
          <div className="flex items-center justify-center gap-2.5 border-t border-line pt-3 md:justify-start md:px-2">
            <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-orange-500/20 text-sm font-bold uppercase text-orange-400">{nick.slice(0, 1)}</span>
            <span className="truncate text-sm font-semibold max-md:sr-only">{nick}</span>
          </div>
        )}
      </div>
    </aside>
  );
}
