// The settings page: Usenet and AllDebrid accounts, coordinator, schedule,
// transfers, proxy, metadata keys and general preferences, one section at a
// time. Leaving with unsaved changes asks first.
import { CalendarClock, CloudDownload, Gauge, Globe, Server, ShieldCheck, SlidersHorizontal, Users } from "lucide-react";
import { useEffect, useRef, useState, type MutableRefObject } from "react";
import { useTranslation } from "react-i18next";
import { CoordinatorJoin } from "../components/CoordinatorJoin";
import EnvSecretHelp from "../components/EnvSecretHelp";
import { MetadataKeys } from "../components/MetadataKeys";
import { NetworkProxy, networkDraft, networkEditable, networkProblem, networkSettings, type NetworkDraft } from "../components/NetworkProxy";
import { ScheduleForm, browserZone, scheduleDraft, schedulePolicy, type ScheduleDraft } from "../components/ScheduleForm";
import { accountsFrom, accountsProblem, profilesFrom, UsenetAccounts, type AccountDraft } from "../components/UsenetAccounts";
import { draftFrom } from "../components/UsenetForm";
import AccountChoice from "../components/AccountChoice";
import { ManifestCard, NebulaCard } from "../components/SourceCards";
import TurboCard from "../components/TurboCard";
import { Button, Field, Input, More, Notice, PasswordInput, Section, Switch } from "../components/ui";
import { setTheme, theme, type Theme } from "../lib/theme";
import { SPEED_LABEL, useSpeedUnit } from "../lib/units";
import TelegramSettings from "../components/TelegramSettings";
import { explain, type FixTarget } from "../lib/errors";
import { ipc, isWeb, normalizeNick, roleDownloads, roleUploads, type Overview, type ProxyCheck, type ProxyProvider, type WorkerConfig } from "../lib/ipc";

function readableAccounts(config: WorkerConfig) {
  return accountsFrom(config).filter((a) => a.enabled && (roleDownloads(a.role) || a.role === "checker"));
}

function uploadLimitMbps(config: WorkerConfig) {
  return Math.round((config.limits.upload * 8 / 1e6) * 10) / 10;
}

function downloadConnections(config: WorkerConfig) {
  return config.limits.download_connections ?? 3;
}

/** Most RAM for the PAR2 data of one file, in MB; 0: automatic. */
function par2RamMb(config: WorkerConfig) {
  return Math.round((config.par2?.max_ram_bytes ?? 0) / 1e6);
}

const PAR2_RAM_MIN_MB = 64;

function accountEdits(accounts: AccountDraft[]) {
  return accounts.map(({ name, role, draft }) => ({ name, role, draft }));
}

/** Runs `proceed` now, or after the user decides what to do with the changes. */
export type LeaveGuard = (proceed: () => void) => void;

const SECTIONS = ["accounts", "collaboration", "schedule", "speed", "network", "keys", "links", "general"] as const;
type SectionKey = (typeof SECTIONS)[number];
const sectionOf: Record<Exclude<FixTarget, null>, SectionKey> = {
  alldebrid: "accounts", source: "accounts", destination: "accounts", telegram: "accounts",
  token: "collaboration", checker: "collaboration", metadata: "keys",
};

export default function SettingsPage({ ov, focus, onRecheck, leaveGuard }: { ov: Overview; focus: FixTarget; onRecheck: () => Promise<unknown>; leaveGuard: MutableRefObject<LeaveGuard | null> }) {
  const { t, i18n } = useTranslation();
  const [cfg, setCfg] = useState<WorkerConfig | null>(null);
  const [apiKey, setApiKey] = useState("");
  const [accounts, setAccounts] = useState<AccountDraft[]>([]);
  const [nick, setNick] = useState("");
  const unit = useSpeedUnit();
  const [upMbps, setUpMbps] = useState(0);
  const [connections, setConnections] = useState(3);
  const [par2Ram, setPar2Ram] = useState(0);
  const [schedule, setSchedule] = useState<ScheduleDraft>(scheduleDraft(null));
  const [network, setNetwork] = useState<NetworkDraft>(networkDraft(null));
  const [proxyChecks, setProxyChecks] = useState<Partial<Record<ProxyProvider, ProxyCheck>>>({});
  const [testingProxy, setTestingProxy] = useState<ProxyProvider | null>(null);
  const [savedProxyPass, setSavedProxyPass] = useState<{ alldebrid: boolean; direct: boolean }>({ alldebrid: false, direct: false });
  const [sinceReset, setSinceReset] = useState(0);
  const [language, setLanguage] = useState("es");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ tone: "good" | "bad" | "warn"; text: string } | null>(null);
  const [confirmLeave, setConfirmLeave] = useState(false);
  const [newUrl, setNewUrl] = useState<string | null>(null);
  const [confirmClose, setConfirmClose] = useState(false);
  const [section, setSection] = useState<SectionKey>(focus ? sectionOf[focus] : "accounts");
  const [look, setLook] = useState<Theme>(theme());
  const afterClose = useRef<(() => void) | null>(null);
  const reload = () => ipc.getConfig().then(fill);
  const headless = isWeb() && !ov.keyring_available;
  const usenetRef = useRef<HTMLDivElement>(null);
  const networkRef = useRef<HTMLDivElement>(null);
  const refs = { alldebrid: useRef<HTMLDivElement>(null), source: usenetRef, destination: usenetRef, token: useRef<HTMLDivElement>(null), metadata: useRef<HTMLDivElement>(null), checker: useRef<HTMLDivElement>(null), telegram: useRef<HTMLDivElement>(null) };

  function fill(c: WorkerConfig) {
    setCfg(c);
    setAccounts(accountsFrom(c));
    setNick(c.nick ?? "");
    setUpMbps(uploadLimitMbps(c));
    setConnections(downloadConnections(c));
    setPar2Ram(par2RamMb(c));
    setSchedule(scheduleDraft(c.schedule));
    setNetwork(networkDraft(c.network));
    setLanguage(c.language);
  }

  useEffect(() => {
    setSavedProxyPass(ov.proxy_passwords_configured ?? { alldebrid: false, direct: false });
    let active = true;
    ipc.getConfig().then((c) => active && fill(c));
    return () => { active = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (ov.proxy_passwords_configured) setSavedProxyPass(ov.proxy_passwords_configured);
  }, [ov.proxy_passwords_configured]);

  useEffect(() => {
    setSinceReset(ov.usage.uploaded_since_reset ?? 0);
  }, [ov.usage.uploaded_since_reset]);

  useEffect(() => {
    if (!focus || !cfg) return;
    setSection(sectionOf[focus]);
    requestAnimationFrame(() => refs[focus].current?.scrollIntoView({ behavior: "smooth", block: "start" }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focus, !!cfg]);

  if (!cfg) {
    leaveGuard.current = null;
    return null;
  }
  const checkerAccounts = readableAccounts(cfg);
  const checkerProfile = cfg.checker ? cfg.checker.profile : cfg.usenet_profiles.find((p) => p.role === "checker")?.name ?? null;
  const checkerUnavailable = checkerProfile !== null && !checkerAccounts.some((a) => a.name === checkerProfile);
  const savedAccountNames = new Set(cfg.usenet_profiles.map((p) => p.name));
  // Compare the editable form after applying its display defaults. The backend
  // config also contains legacy fields and values the form rounds for display.
  const nonNetworkChanges = (!headless && apiKey.trim() !== "")
    || nick !== (cfg.nick ?? "")
    || language !== cfg.language
    || upMbps !== uploadLimitMbps(cfg)
    || connections !== downloadConnections(cfg)
    || par2Ram !== par2RamMb(cfg)
    || JSON.stringify(schedule) !== JSON.stringify(scheduleDraft(cfg.schedule))
    || JSON.stringify(accountEdits(accounts)) !== JSON.stringify(accountEdits(accountsFrom(cfg)));
  const networkChanged = JSON.stringify(networkEditable(network)) !== JSON.stringify(networkEditable(networkDraft(cfg.network)));
  const hasChanges = nonNetworkChanges || networkChanged;
  const askingToClose = confirmClose && hasChanges;

  leaveGuard.current = (proceed) => {
    if (busy) return;
    if (!hasChanges) return proceed();
    afterClose.current = proceed;
    setConfirmClose(true);
  };

  function close() {
    setConfirmClose(false);
    afterClose.current?.();
    afterClose.current = null;
  }

  function build(): WorkerConfig {
    const { profiles, active, source: src } = profilesFrom(accounts, cfg!);
    const checker = cfg!.checker;
    const checkerRemoved = checker?.profile && !profiles.some(
      (p) => p.name === checker.profile && (roleDownloads(p.role) || p.role === "checker"),
    );
    return {
      ...cfg!,
      language,
      nick: normalizeNick(nick) ?? null,
      usenet_profiles: profiles,
      active_usenet_profile: active,
      source_usenet_profile: src,
      checker: checkerRemoved ? { profile: null } : checker,
      limits: { ...cfg!.limits, upload: Math.max(0, Math.round((upMbps * 1e6) / 8)), download_connections: connections },
      // untouched, it keeps the exact bytes set from the CLI
      par2: par2Ram === par2RamMb(cfg!) ? cfg!.par2 : { redundancy_percent: 5, ...cfg!.par2, max_ram_bytes: par2Ram > 0 ? par2Ram * 1e6 : null },
      schedule: schedulePolicy(cfg!.schedule, schedule),
      network: networkSettings(network),
    };
  }

  async function storeProxySecrets() {
    if (headless) return;
    const nextSaved = { ...savedProxyPass };
    for (const provider of ["alldebrid", "direct"] as const) {
      const p = network[provider];
      try {
        if (p.clearPass) {
          await ipc.setSecret("proxy", "", provider);
          nextSaved[provider] = false;
        } else if (p.pass.trim()) {
          await ipc.setSecret("proxy", p.pass, provider);
          nextSaved[provider] = true;
        }
      } catch (e) {
        if (String(e) !== "no_keyring") throw e;
        if (p.pass.trim()) nextSaved[provider] = true;
        setMsg({ tone: "warn", text: t("err.noKeyring") });
      }
    }
    setSavedProxyPass(nextSaved);
  }

  async function storeSecrets() {
    if (headless) return;
    const put = async (kind: "alldebrid" | "usenet", v: string, p?: string) => {
      try {
        await ipc.setSecret(kind, v, p);
      } catch (e) {
        if (String(e) !== "no_keyring") throw e;
        setMsg({ tone: "warn", text: t("err.noKeyring") });
      }
    };
    if (apiKey.trim()) await put("alldebrid", apiKey);
    for (const a of accounts) if (a.draft.pass) await put("usenet", a.draft.pass, a.name);
    await storeProxySecrets();
  }

  /** Reflect the saved values while preserving edits made during the request. */
  function applySavedConfig(next: WorkerConfig) {
    setCfg(next);
    setApiKey((value) => value === apiKey ? "" : value);
    setNick((value) => value === nick ? next.nick ?? "" : value);
    setUpMbps((value) => value === upMbps ? uploadLimitMbps(next) : value);
    setConnections((value) => value === connections ? downloadConnections(next) : value);
    setPar2Ram((value) => value === par2Ram ? par2RamMb(next) : value);
    setSchedule((value) => value === schedule ? scheduleDraft(next.schedule) : value);
    setNetwork((value) => value === network ? networkDraft(next.network) : value);
    setAccounts((drafts) => drafts.map((a) => {
      const submitted = accounts.find((p) => p.name === a.name);
      const saved = next.usenet_profiles.find((p) => p.name === a.name);
      return saved && a.draft === submitted?.draft ? { ...a, kept: true, draft: draftFrom(saved) } : a;
    }));
  }

  function validateAccounts() {
    const problem = accountsProblem(accounts, headless);
    if (!problem) return true;
    setSection("accounts");
    usenetRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    setMsg({ tone: "bad", text: t(problem) });
    return false;
  }

  function validateNetwork(draft = network) {
    const problem = networkProblem(draft);
    if (!problem) return true;
    setSection("network");
    networkRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    setMsg({ tone: "bad", text: t(problem) });
    return false;
  }

  function validatePar2Ram() {
    if (par2Ram === 0 || par2Ram >= PAR2_RAM_MIN_MB || par2Ram === par2RamMb(cfg!)) return true;
    setSection("speed");
    setMsg({ tone: "bad", text: t("settings.par2RamLow", { min: PAR2_RAM_MIN_MB }) });
    return false;
  }

  async function toggleNetworkMaster(enabled: boolean) {
    const nextDraft: NetworkDraft = { ...network, enabled };
    setNetwork(nextDraft);
    setProxyChecks({});
    // Toggle immediately without restarting the worker when there are no
    // pending network edits and the resulting configuration is valid.
    if (!networkChanged && networkProblem(nextDraft) === null) {
      if (busy) return;
      setBusy(true);
      setMsg(null);
      try {
        const current = await ipc.getConfig();
        const next: WorkerConfig = { ...current, network: networkSettings(nextDraft) };
        await ipc.saveConfig(next, false);
        setCfg(next);
        setNetwork(networkDraft(next.network));
        setMsg({ tone: "good", text: t(enabled ? "network.enabledSaved" : "network.disabledSaved") });
      } catch (e) {
        await ipc.getConfig().then((c) => { setCfg(c); setNetwork(networkDraft(c.network)); }).catch(() => {});
        setMsg({ tone: "bad", text: t(`err.${explain(e).key}`) });
      } finally {
        setBusy(false);
      }
    }
  }

  async function testProxy(provider: ProxyProvider) {
    if (busy || !validateNetwork()) return;
    setBusy(true);
    setTestingProxy(provider);
    setMsg(null);
    try {
      const current = await ipc.getConfig();
      const next: WorkerConfig = { ...current, network: networkSettings(network) };
      await storeProxySecrets();
      await ipc.saveConfig(next, false);
      setCfg((prev) => prev ? { ...prev, network: next.network } : next);
      setNetwork(networkDraft(next.network));
      const res = await ipc.checkNetworkProxy(provider);
      setProxyChecks((prev) => ({ ...prev, [provider]: res }));
      setMsg({ tone: "good", text: t("settings.testOk") });
    } catch (e) {
      setProxyChecks((prev) => {
        const copy = { ...prev };
        delete copy[provider];
        return copy;
      });
      setMsg({ tone: "bad", text: t(`err.${explain(e).key}`) });
    } finally {
      setTestingProxy(null);
      setBusy(false);
    }
  }

  async function saveImmediate(change: (current: WorkerConfig) => WorkerConfig | null, message: string) {
    if (busy) return;
    setBusy(true);
    setMsg(null);
    function syncSavedConfig(current: WorkerConfig) {
      setCfg(current);
      const saved = new Map(current.usenet_profiles.map((p) => [p.name, p.enabled !== false]));
      setAccounts((drafts) => drafts.map((a) => ({ ...a, enabled: saved.get(a.name) ?? a.enabled })));
    }
    try {
      const current = await ipc.getConfig();
      const next = change(current);
      if (!next) {
        syncSavedConfig(current);
        setMsg({ tone: "bad", text: t("accounts.unavailable") });
        return;
      }
      await ipc.saveConfig(next, true);
      syncSavedConfig(next);
      setMsg({ tone: "good", text: message });
    } catch (e) {
      // Reload the saved settings if restarting the worker failed after the write.
      await ipc.getConfig().then(syncSavedConfig).catch(() => {});
      setMsg({ tone: "bad", text: t(`err.${explain(e).key}`) });
    } finally {
      setBusy(false);
    }
    void onRecheck().catch(() => {});
  }

  function setAccountEnabled(name: string, enabled: boolean) {
    return saveImmediate((current) => current.usenet_profiles.some((p) => p.name === name)
      ? { ...current, usenet_profiles: current.usenet_profiles.map((p) => p.name === name ? { ...p, enabled } : p) }
      : null, t(enabled ? "accounts.enabledSaved" : "accounts.disabledSaved"));
  }

  function setChecker(profile: string | null) {
    return saveImmediate((current) => profile === null || readableAccounts(current).some((a) => a.name === profile)
      ? { ...current, checker: { profile } }
      : null, t(profile === null ? "checker.disabledSaved" : "checker.saved"));
  }

  async function save(closeAfter = false) {
    if (busy) return;
    if (normalizeNick(nick) === undefined) {
      setConfirmClose(false);
      setSection("collaboration");
      return setMsg({ tone: "bad", text: t("err.nick") });
    }
    // No anonymous collaborators: a joined worker cannot drop its nick.
    if (normalizeNick(nick) === null && ov.coordinator_joined) {
      setConfirmClose(false);
      setSection("collaboration");
      return setMsg({ tone: "bad", text: t("err.nickMissing") });
    }
    if (!validateAccounts() || !validateNetwork() || !validatePar2Ram()) {
      setConfirmClose(false);
      return;
    }
    setBusy(true);
    setMsg(null);
    try {
      const next = build();
      await storeSecrets();
      await ipc.saveConfig(next, nonNetworkChanges);
      applySavedConfig(next);
      if (language !== i18n.language) i18n.changeLanguage(language);
      if (closeAfter) close();
      else setMsg((m) => m ?? { tone: "good", text: t("settings.saved") });
    } catch (e) {
      setConfirmClose(false);
      setMsg({ tone: "bad", text: t(`err.${explain(e).key}`) });
    } finally {
      setBusy(false);
    }
  }

  /** Saves first (the backend tests what is stored), then tests. */
  async function test(target: "alldebrid" | AccountDraft) {
    const side = target === "alldebrid" || !roleUploads(target.role) ? "source" : "destination";
    if (target !== "alldebrid" && !validateAccounts()) return;
    if (!validateNetwork() || !validatePar2Ram()) return;
    setBusy(true);
    setMsg(null);
    try {
      const next = build();
      await storeSecrets();
      const previousRoles = new Map(accountsFrom(cfg!).map((a) => [a.name, a.role]));
      const changedAccounts = previousRoles.size !== next.usenet_profiles.length
        || next.usenet_profiles.some((p) => previousRoles.get(p.name) !== p.role);
      await ipc.saveConfig(next, changedAccounts || (target !== "alldebrid" && target.role === "checker"));
      applySavedConfig(next);
      if (target === "alldebrid") {
        if (!(await ipc.checkAlldebrid()).premium) return setMsg({ tone: "bad", text: t("err.alldebridPremium") });
      }
      else {
        const r = await ipc.checkUsenet(side, target.name);
        if (roleUploads(target.role) && r.posting_allowed === false) return setMsg({ tone: "bad", text: t("err.cannotPost") });
      }
      setMsg({ tone: "good", text: t("settings.testOk") });
    } catch (e) {
      setMsg({ tone: "bad", text: t(`err.${explain(e, side).key}`) });
    } finally {
      setBusy(false);
    }
  }

  async function resetCap() {
    setBusy(true);
    setMsg(null);
    try {
      await ipc.resetUploadCap();
      setSinceReset(0);
      setMsg({ tone: "good", text: t("settings.resetDone") });
    } catch (e) {
      setMsg({ tone: "bad", text: t(`err.${explain(e).key}`) });
    } finally {
      setBusy(false);
    }
  }

  async function changeUrl() {
    if (newUrl === null) return;
    setBusy(true);
    setMsg(null);
    try {
      await ipc.setCoordinatorUrl(newUrl.trim());
      setNewUrl(null);
      setMsg({ tone: "good", text: t("settings.urlChanged") });
      void onRecheck().catch(() => {});
    } catch (e) {
      const key = explain(e).key;
      // The token is fine: it is the new address that does not know it.
      setMsg({ tone: "bad", text: key === "token" ? t("settings.urlRejected") : t(`err.${key}`) });
    } finally {
      setBusy(false);
    }
  }

  async function leave() {
    setBusy(true);
    try {
      await ipc.leave();
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mx-auto flex min-h-full w-full max-w-5xl flex-col px-4 pt-6 sm:px-6">
      <h1 className="mb-4 text-2xl font-bold tracking-tight">{t("settings.title")}</h1>
      <div className="flex flex-1 flex-col gap-5 sm:flex-row" inert={askingToClose}>
        <nav className="flex shrink-0 gap-1 overflow-x-auto sm:w-44 sm:flex-col" aria-label={t("settings.title")}>
          {SECTIONS.map((k) => (
            <button
              key={k}
              type="button"
              aria-current={section === k ? "page" : undefined}
              onClick={() => setSection(k)}
              className={"shrink-0 rounded-xl px-3 py-2 text-left text-sm font-semibold " + (section === k ? "bg-violet-500/15 text-ink" : "text-muted hover:bg-field hover:text-ink")}
            >
              {t(`settings.sections.${k}`)}
            </button>
          ))}
        </nav>
        <div className="min-w-0 flex-1 pb-6">
          <div hidden={section !== "accounts"} className="space-y-4">
        <AccountChoice ov={ov} onChanged={async () => { await reload(); await onRecheck(); }} disabled={hasChanges} />
        <div ref={usenetRef}>
          <Section title={t("accounts.title")} icon={<Server size={16} />}>
            <p className="text-xs text-muted">{t("accounts.text")}</p>
            <UsenetAccounts value={accounts} onChange={setAccounts} onTest={(a) => test(a)} onToggle={setAccountEnabled} savedNames={savedAccountNames} busy={busy} headless={headless} onRecheck={onRecheck} />
          </Section>
        </div>

        <div ref={refs.alldebrid}>
          <Section title="AllDebrid" icon={<CloudDownload size={16} />} aside={<TestButton onClick={() => test("alldebrid")} disabled={busy} />}>
            {headless ? <EnvSecretHelp name="REBORN_ALLDEBRID_API_KEY_FILE" onRecheck={onRecheck} /> :
              <Field label={t("settings.apikey")}><PasswordInput value={apiKey} onChange={(e) => setApiKey(e.target.value)} placeholder={ov.alldebrid_configured ? t("settings.apikeyKept") : ""} /></Field>}
          </Section>
        </div>

        <div ref={refs.telegram}>
          <TelegramSettings onChange={onRecheck} />
        </div>

          </div>
          <div hidden={section !== "collaboration"} className="space-y-4">
        <div ref={refs.token}>
          <Section title={t("settings.uploader")} icon={<Users size={16} />}>
            {headless && ov.coordinator_joined && <EnvSecretHelp name="REBORN_COORDINATOR_TOKEN_FILE" onRecheck={onRecheck} coordinator />}
            <Field label={t("settings.nick")} hint={t("setup.token.nickHint")}>
              <Input value={nick} onChange={(e) => setNick(e.target.value)} placeholder="@" maxLength={33} />
            </Field>
            {!ov.coordinator_joined ? (
              <CoordinatorJoin ov={ov} nick={nick} headless={headless} onJoined={onRecheck} />
            ) : (
            <>
            <div className="flex flex-wrap items-center justify-between gap-3 text-sm">
              <span className="min-w-0 max-w-full">
                <span className="block text-xs text-muted">{t("settings.coordinator")}</span>
                <span className="block truncate font-medium">{ov.coordinator_url ?? "—"}</span>
              </span>
              {!confirmLeave && newUrl === null && (
                <div className="ml-auto flex shrink-0 gap-2">
                  <Button variant="secondary" className="h-8 px-3 text-xs" onClick={() => setNewUrl(ov.coordinator_url ?? "https://")}>
                    {t("settings.changeUrl")}
                  </Button>
                  <Button variant="danger" className="h-8 px-3 text-xs" onClick={() => setConfirmLeave(true)}>
                    {t("settings.leave")}
                  </Button>
                </div>
              )}
            </div>
            <Switch
              checked={cfg.coordinator.copy_to_1fichier === true}
              onChange={(on) => void saveImmediate((current) => ({ ...current, coordinator: { ...current.coordinator, copy_to_1fichier: on } }), t(on ? "settings.copiesOn" : "settings.copiesOff"))}
              label={t("settings.copies")}
              hint={t("settings.copiesHint")}
              disabled={busy}
            />
            {newUrl !== null && (
              <Field label={t("settings.newUrl")} hint={t("settings.newUrlHint")}>
                <div className="flex gap-2">
                  <Input value={newUrl} onChange={(e) => setNewUrl(e.target.value)} placeholder="https://" autoFocus />
                  <Button variant="ghost" className="h-10 shrink-0 px-2 text-xs" onClick={() => setNewUrl(null)}>
                    {t("common.cancel")}
                  </Button>
                  <Button className="h-10 shrink-0 px-3 text-xs" onClick={changeUrl} loading={busy} disabled={!/^https?:\/\/./.test(newUrl.trim()) || newUrl.trim() === ov.coordinator_url}>
                    {t("settings.changeUrlYes")}
                  </Button>
                </div>
              </Field>
            )}
            {confirmLeave && (
              <Notice
                tone="warn"
                action={
                  <div className="flex shrink-0 gap-2">
                    <Button variant="ghost" className="h-8 px-2 text-xs" onClick={() => setConfirmLeave(false)}>
                      {t("common.cancel")}
                    </Button>
                    <Button variant="danger" className="h-8 px-3 text-xs" onClick={leave} loading={busy}>
                      {t("settings.leaveYes")}
                    </Button>
                  </div>
                }
              >
                {t("settings.leaveConfirm")}
              </Notice>
            )}
            </>
            )}
          </Section>
        </div>

        <div ref={refs.checker}>
          <Section title={t("checker.tab")} icon={<ShieldCheck size={16} />}>
            <Field label={t("checker.account")} hint={t("checker.help")}>
              <select aria-label={t("checker.account")} value={checkerProfile ?? ""} onChange={(e) => setChecker(e.target.value || null)} disabled={busy} className="h-10 w-full rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none">
                <option value="">{t("checker.disabled")}</option>
                {checkerUnavailable && <option value={checkerProfile} disabled>{t("checker.unavailable", { account: checkerProfile })}</option>}
                {checkerAccounts.map((a) => (
                  <option key={a.name} value={a.name}>{a.draft.host.trim() || a.name}{a.draft.user.trim() ? ` · ${a.draft.user.trim()}` : ""}</option>
                ))}
              </select>
            </Field>
          </Section>
        </div>
          </div>
          <div hidden={section !== "schedule"} className="space-y-4">
        <Section title={t("settings.schedule")} icon={<CalendarClock size={16} />}>
          <ScheduleForm value={schedule} onChange={setSchedule} timezone={cfg.schedule?.timezone ?? browserZone()} uploadedSinceReset={sinceReset} onResetCap={resetCap} busy={busy} />
        </Section>

          </div>
          <div hidden={section !== "speed"} className="space-y-4">
        <TurboCard />
        <Section title={t("settings.speed")} icon={<Gauge size={16} />}>
          <Field label={t("settings.uploadLimit")} hint={t("settings.uploadLimitHint", { unit: SPEED_LABEL[unit] })}>
            {/* kept in Mbps; with bytes, one decimal of MB/s fits it exactly */}
            {unit === "bits"
              ? <Input type="number" min={0} step={1} value={upMbps} onChange={(e) => setUpMbps(Number(e.target.value))} />
              : <Input type="number" min={0} step={0.1} value={Math.round((upMbps / 8) * 100) / 100} onChange={(e) => setUpMbps(Math.round(Number(e.target.value) * 10) * 8 / 10)} />}
          </Field>
          <Field label={t("settings.downloadConnections")} hint={t("settings.downloadConnectionsHint")}>
            <div className="flex items-center gap-3">
              <input type="range" aria-label={t("settings.downloadConnections")} min={1} max={10} step={1} value={connections} onChange={(e) => setConnections(Number(e.target.value))} className="flex-1" />
              <span className="w-6 text-right text-sm font-medium text-ink">{connections}</span>
            </div>
          </Field>
          <Notice tone="warn">{t("settings.downloadConnectionsWarning")}</Notice>
          <Field label={t("settings.par2Ram")} hint={t("settings.par2RamHint")}>
            <Input type="number" min={0} step={1} value={par2Ram} onChange={(e) => setPar2Ram(Math.max(0, Math.round(Number(e.target.value) || 0)))} />
          </Field>
        </Section>
          </div>
          <div hidden={section !== "network"} className="space-y-4">
        <div ref={networkRef}>
          <Section title={t("network.title")} icon={<Globe size={16} />}>
            <NetworkProxy
              value={network}
              onChange={(next) => { setNetwork(next); setProxyChecks({}); }}
              onToggleMaster={toggleNetworkMaster}
              onTest={testProxy}
              checks={proxyChecks}
              savedPasswords={savedProxyPass}
              testing={testingProxy}
              busy={busy}
              headless={headless}
              onRecheck={onRecheck}
            />
          </Section>
        </div>

          </div>
          <div hidden={section !== "keys"} className="space-y-4">
        <div ref={refs.metadata}>
          <MetadataKeys open={section === "keys"} headless={headless} onRecheck={onRecheck} />
        </div>

          </div>
          <div hidden={section !== "links"} className="space-y-4">
        <ManifestCard service="pelis" />
        <ManifestCard service="peerflix" />
        <NebulaCard />
        <p className="px-1 text-xs text-muted">{t("links.manifest.more")}</p>
          </div>
          <div hidden={section !== "general"} className="space-y-4">
        <Section title={t("settings.general")} icon={<SlidersHorizontal size={16} />}>
          <Field label={t("settings.theme")}>
            <div className="grid grid-cols-3 gap-2">
              {(["dark", "light", "system"] as const).map((k) => (
                <button
                  key={k}
                  type="button"
                  aria-pressed={look === k}
                  onClick={() => { setTheme(k); setLook(k); }}
                  className={`h-10 rounded-xl border text-sm font-medium ${look === k ? "border-violet-500 bg-violet-500/10 text-violet-700 dark:text-violet-300" : "border-line bg-field text-muted"}`}
                >
                  {t(`settings.themes.${k}`)}
                </button>
              ))}
            </div>
          </Field>
          <Field label={t("settings.language")}>
            <div className="grid grid-cols-2 gap-2">
              {(["es", "en"] as const).map((l) => (
                <button
                  key={l}
                  onClick={() => setLanguage(l)}
                  className={`h-10 rounded-xl border text-sm font-medium ${language === l ? "border-violet-500 bg-violet-50 text-violet-700 dark:bg-violet-500/10 dark:text-violet-300" : "border-line bg-card text-muted"}`}
                >
                  {l === "es" ? "Español" : "English"}
                </button>
              ))}
            </div>
          </Field>
          <More label={t("settings.advanced")}>
            <p className="text-xs text-muted">{t("settings.version", { v: ov.app_version })}</p>
          </More>
        </Section>
          </div>
        </div>
      </div>
      {(msg || hasChanges) && (
        <div className="sticky bottom-0 space-y-2 border-t border-line bg-bg py-3">
          {msg && <Notice tone={msg.tone}>{msg.text}</Notice>}
          {askingToClose ? (
            <div className="space-y-2" role="group" aria-label={t("settings.unsaved")}>
              <Notice tone="warn">{t("settings.unsaved")}</Notice>
              <div className="flex flex-wrap justify-end gap-2">
                <Button variant="ghost" className="px-3" autoFocus onClick={() => setConfirmClose(false)} disabled={busy}>{t("settings.keepEditing")}</Button>
                <Button variant="secondary" className="px-3" onClick={async () => { await reload(); close(); }} disabled={busy}>{t("settings.discard")}</Button>
                <Button className="px-3" onClick={() => save(true)} loading={busy}>{t("settings.saveAndClose")}</Button>
              </div>
            </div>
          ) : hasChanges && (
            <Button onClick={() => save()} loading={busy} className="w-full">
              {t("settings.save")}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

function TestButton({ onClick, disabled }: { onClick: () => void; disabled?: boolean }) {
  const { t } = useTranslation();
  return (
    <Button variant="ghost" className="h-7 px-2.5 text-xs" onClick={onClick} disabled={disabled}>
      {t("settings.test")}
    </Button>
  );
}
