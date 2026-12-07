// Usenet account management, including existing dedicated checker accounts.
import { ArrowDown, ArrowDownUp, ArrowUp, ChevronDown, Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import { MAX_USENET_ACCOUNTS, PROFILE, effectiveConnections, roleDownloads, roleUploads, type UsenetProfile, type UsenetRole, type WorkerConfig } from "../lib/ipc";
import EnvSecretHelp from "./EnvSecretHelp";
import { Button, Notice, Switch } from "./ui";
import { draftFrom, draftMissing, profileFrom, UsenetForm, type UsenetDraft } from "./UsenetForm";

export interface AccountDraft {
  name: string;
  role: UsenetRole;
  enabled: boolean;
  draft: UsenetDraft;
  /** A password is already stored for this account. */
  kept: boolean;
  open: boolean;
}

/** Same inference as the backend (`WorkerConfig::role_of`) for old configs:
 * the publishing account only uploads, a separate source account downloads. */
function roleOf(c: WorkerConfig, p: UsenetProfile): UsenetRole | null {
  if (p.role) return p.role;
  if (p.name === c.active_usenet_profile) return "upload";
  return p.name === c.source_usenet_profile ? "download" : null;
}

export function accountsFrom(c: WorkerConfig): AccountDraft[] {
  const list = c.usenet_profiles
    .map((p) => ({ p, role: roleOf(c, p) }))
    .filter((x): x is { p: UsenetProfile; role: UsenetRole } => x.role !== null)
    .map(({ p, role }) => ({ name: p.name, role, enabled: p.enabled !== false, draft: draftFrom(p), kept: true, open: false }));
  if (!list.some((a) => a.role !== "checker")) {
    const name = list.some((a) => a.name === PROFILE.destination) ? freeName(list) : PROFILE.destination;
    list.unshift({ name, role: "upload", enabled: true, draft: draftFrom(), kept: false, open: true });
  }
  return list;
}

function freeName(list: AccountDraft[]): string {
  for (let i = list.length + 1; ; i++) {
    const n = `cuenta-${i}`;
    if (!list.some((a) => a.name === n)) return n;
  }
}

/** Profiles plus the preferred upload/download account for the config. */
export function profilesFrom(list: AccountDraft[], previous: WorkerConfig) {
  const profiles = list.map((a) => {
    const profile = profileFrom(a.name, a.draft, previous.usenet_profiles.find((p) => p.name === a.name));
    return { ...profile, role: a.role, enabled: a.enabled, newsgroups: a.role === "checker" ? [] : profile.newsgroups };
  });
  const uploaders = list.filter((a) => roleUploads(a.role));
  const readers = list.filter((a) => roleDownloads(a.role));
  return {
    profiles,
    active: (uploaders.find((a) => a.name === previous.active_usenet_profile) ?? uploaders[0])?.name ?? null,
    source: (readers.find((a) => a.name === previous.source_usenet_profile) ?? readers[0])?.name ?? null,
  };
}

/** First problem that blocks saving, as an i18n key. */
export function accountsProblem(list: AccountDraft[], headless = false): string | null {
  if (!list.some((a) => roleUploads(a.role))) return "accounts.needUpload";
  // Headless (web without keyring): passwords come from files, not the form.
  if (list.some((a) => draftMissing(a.draft, a.kept || headless))) return "accounts.incomplete";
  return null;
}

const roles: { role: UsenetRole; icon: typeof ArrowUp }[] = [
  { role: "download", icon: ArrowDown },
  { role: "upload", icon: ArrowUp },
  { role: "both", icon: ArrowDownUp },
];

export function UsenetAccounts({
  value,
  onChange,
  onTest,
  onToggle,
  savedNames,
  busy,
  headless = false,
  onRecheck,
}: {
  value: AccountDraft[];
  onChange: (v: AccountDraft[]) => void;
  onTest: (a: AccountDraft) => void;
  onToggle: (name: string, enabled: boolean) => void;
  savedNames: ReadonlySet<string>;
  busy?: boolean;
  /** Web without keyring: each password is read from a file instead. */
  headless?: boolean;
  onRecheck?: () => Promise<unknown>;
}) {
  const { t } = useTranslation();
  const transferCount = value.filter((a) => a.role !== "checker").length;
  const set = (name: string, p: Partial<AccountDraft>) => onChange(value.map((a) => (a.name === name ? { ...a, ...p } : a)));
  function add() {
    onChange([...value.map((a) => ({ ...a, open: false })), { name: freeName(value), role: "download", enabled: true, draft: draftFrom(), kept: false, open: true }]);
  }
  return (
    <div className="space-y-3">
      {value.map((a, i) => {
        const missing = draftMissing(a.draft, a.kept || headless);
        const dedicated = a.role === "checker";
        const connectionLimit = dedicated ? 4 : undefined;
        const accountName = a.draft.host.trim() || t("accounts.unnamed", { n: i + 1 });
        const accountLabel = [accountName, a.draft.user.trim()].filter(Boolean).join(" · ");
        return (
          <div key={a.name} className="rounded-xl border border-line bg-field/40">
            <div className="flex flex-wrap items-center gap-2 p-3">
              <div className="flex min-w-0 flex-1 basis-48 items-center gap-2">
                <button type="button" aria-expanded={a.open} onClick={() => set(a.name, { open: !a.open })} className="flex min-w-0 flex-1 items-center gap-2 text-left">
                  <ChevronDown size={15} className={`shrink-0 text-muted transition-transform ${a.open ? "rotate-180" : ""}`} />
                  <span className="min-w-0">
                    <span className="block truncate text-sm font-medium">{accountName}</span>
                    <span className={`block text-xs ${missing ? "text-amber-600 dark:text-amber-400" : "text-muted"}`}>
                      {!a.enabled ? t("accounts.disabled") : missing ? t("accounts.missing") : t("accounts.summary", { user: a.draft.user, n: Math.min(connectionLimit ?? Infinity, effectiveConnections(a.draft.conns, a.draft.percent)) })}
                    </span>
                  </span>
                </button>
                <Switch checked={a.enabled} onChange={(enabled) => onToggle(a.name, enabled)} label={t("accounts.enabled", { account: accountLabel })} hint={savedNames.has(a.name) ? undefined : t("accounts.saveBeforeToggle")} disabled={busy || !savedNames.has(a.name)} hideLabel />
              </div>
              {dedicated ? <span className="text-xs text-muted">{t("checker.tab")}</span> : <div role="radiogroup" aria-label={t("accounts.role")} className="flex shrink-0 rounded-lg border border-line bg-card p-0.5">
                {roles.map(({ role, icon: Icon }) => (
                  <button
                    key={role}
                    type="button"
                    role="radio"
                    aria-checked={a.role === role}
                    title={t(`accounts.roleHint.${role}`)}
                    onClick={() => set(a.name, { role })}
                    className={`flex h-7 items-center gap-1 rounded-md px-2 text-xs font-medium ${a.role === role ? "bg-violet-600 text-white" : "text-muted hover:text-ink"}`}
                  >
                    <Icon size={12} />
                    {t(`accounts.roles.${role}`)}
                  </button>
                ))}
              </div>}
            </div>
            {a.open && (
              <div className="fade-in space-y-3 border-t border-line p-3">
                <UsenetForm value={a.draft} onChange={(draft) => set(a.name, { draft })} passKept={a.kept} showGroup={roleUploads(a.role)} hidePassword={headless} connectionLimit={connectionLimit} />
                {headless && onRecheck && <EnvSecretHelp name={`REBORN_USENET_${a.name.replaceAll("-", "_").toUpperCase()}_PASSWORD_FILE`} onRecheck={onRecheck} />}
                <div className="flex justify-end gap-2">
                  {(dedicated || transferCount > 1) && (
                    <Button variant="danger" className="h-8 px-3 text-xs" icon={<Trash2 size={13} />} onClick={() => onChange(value.filter((p) => p.name !== a.name))}>
                      {t("accounts.remove")}
                    </Button>
                  )}
                  <Button variant="secondary" className="h-8 px-3 text-xs" disabled={busy || missing || !a.enabled} onClick={() => onTest(a)}>
                    {t(dedicated ? "checker.test" : "settings.test")}
                  </Button>
                </div>
              </div>
            )}
          </div>
        );
      })}
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-muted">{t("accounts.count", { n: transferCount, max: MAX_USENET_ACCOUNTS })}</span>
        <Button
          variant="secondary"
          className="h-8 px-3 text-xs"
          icon={<Plus size={14} />}
          disabled={busy || transferCount >= MAX_USENET_ACCOUNTS}
          onClick={add}
        >
          {t("accounts.add")}
        </Button>
      </div>
      {!value.some((a) => roleUploads(a.role)) && <Notice tone="bad">{t("accounts.needUpload")}</Notice>}
    </div>
  );
}
