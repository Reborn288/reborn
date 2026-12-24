// The left menu: the pages, the update button, the settings and who you are.
// On a narrow window only the icons show.
import { Gauge, LayoutGrid, House, Link2, LogOut, MessageSquare, Settings2, Upload as UploadIcon } from "lucide-react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import logo from "../assets/logo.png";
import type { Overview } from "../lib/ipc";
import { SPEED_LABEL, setSpeedUnit, useSpeedUnit, type SpeedUnit } from "../lib/units";
import UpdateButton from "./UpdateButton";

export type Page = "collaborate" | "upload" | "links" | "catalog" | "requests" | "renamer" | "settings";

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
    <aside className="flex h-screen w-16 shrink-0 flex-col overflow-y-auto gap-1.5 border-r border-line bg-side px-2 py-4 md:w-52 md:px-3">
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
        {item("links", <Link2 size={18} />, t("links.tab"))}
      </nav>
      <div className="mt-auto space-y-1.5">
        <div className="flex justify-center md:justify-start md:px-2 max-md:[&_button]:gap-1 max-md:[&_button]:px-1 max-md:[&_button]:text-[10px] max-md:[&_svg]:hidden">
          <UpdateButton status={ov.update_status} version={ov.app_version} onUpdated={onRecheck} />
        </div>
        <UnitSwitch />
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

/** Mbps or MB/s, for every speed in the app. One button on a narrow window. */
function UnitSwitch() {
  const { t } = useTranslation();
  const unit = useSpeedUnit();
  const title = t("units.title", { unit: t(`units.${unit}`) });
  return (
    <>
      <div role="group" aria-label={title} className="px-2 py-1 max-md:hidden">
        <div className="mb-1.5 flex items-center gap-1.5 text-xs font-medium text-muted"><Gauge size={14} />{title}</div>
        <div className="grid grid-cols-2 gap-1 rounded-xl border border-line bg-field p-1">
          {(["bits", "bytes"] as SpeedUnit[]).map((u) => (
            <button
              key={u}
              type="button"
              aria-pressed={unit === u}
              title={t(`units.${u}Hint`)}
              onClick={() => setSpeedUnit(u)}
              className={"h-7 rounded-lg text-xs font-bold transition-colors " + (unit === u ? "bg-violet-500/25 text-ink" : "text-muted hover:text-ink")}
            >
              {SPEED_LABEL[u]}
            </button>
          ))}
        </div>
      </div>
      <button
        type="button"
        title={title}
        aria-label={title}
        onClick={() => setSpeedUnit(unit === "bits" ? "bytes" : "bits")}
        className="flex w-full flex-col items-center gap-0.5 rounded-xl py-1.5 text-[10px] font-bold text-muted hover:bg-field hover:text-ink md:hidden"
      >
        <Gauge size={18} />
        {SPEED_LABEL[unit]}
      </button>
    </>
  );
}
