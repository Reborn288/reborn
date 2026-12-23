import { Power } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Card, Field, Logo, Notice, PasswordInput } from "./components/ui";
import Sidebar, { type Page } from "./components/Sidebar";
import type { FixTarget } from "./lib/errors";
import { ipc, isWeb, onAuthenticationRequired, webLogin, webLogout, webSession, webUi, type Overview } from "./lib/ipc";
import ServerPicker from "./components/ServerPicker";
import Dashboard from "./pages/Dashboard";
import MediaRenamer from "./pages/MediaRenamer";
import Catalog from "./pages/Catalog";
import Requests from "./pages/Requests";
import SettingsPage, { type LeaveGuard } from "./pages/SettingsPage";
import Upload from "./pages/Upload";
import Setup from "./pages/Setup";
import { useSpeedUnit } from "./lib/units";

/** Global poweroff countdown shown across all tabs so it can never be missed. */
function PoweroffBanner({ poweroffAt, onChanged }: { poweroffAt: number | null | undefined; onChanged: () => void }) {
  const { t } = useTranslation();
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    if (!poweroffAt) return;
    setNowSec(Math.floor(Date.now() / 1000));
    const id = window.setInterval(() => setNowSec(Math.floor(Date.now() / 1000)), 1000);
    return () => window.clearInterval(id);
  }, [poweroffAt]);
  if (!poweroffAt) return null;
  const remaining = Math.max(0, poweroffAt - nowSec);
  return (
    <div className="mx-auto w-full max-w-6xl px-4 pt-3 sm:px-6">
      <Notice
        tone="bad"
        action={
          <div className="flex shrink-0 gap-2">
            <Button
              variant="secondary"
              className="h-8 px-3 text-xs"
              onClick={async () => {
                await ipc.cancelPoweroff();
                onChanged();
              }}
            >
              {t("dash.after.cancelPoweroff")}
            </Button>
            <Button
              variant="danger"
              className="h-8 px-3 text-xs"
              onClick={async () => {
                await ipc.poweroffNow();
                onChanged();
              }}
            >
              {t("dash.after.poweroffNow")}
            </Button>
          </div>
        }
      >
        <span className="flex items-center gap-2 font-medium tabular-nums">
          <Power size={15} className="shrink-0" />
          {t("dash.after.poweroffCountdown", { s: remaining })}
        </span>
      </Notice>
    </div>
  );
}

export default function App() {
  useSpeedUnit(); // every speed on screen follows the chosen unit
  const { i18n, t } = useTranslation();
  const [page, setPage] = useState<Page>("collaborate");
  const [ov, setOv] = useState<Overview | null>(null);
  const [setup, setSetup] = useState(false);
  const [focus, setFocus] = useState<FixTarget>(null);
  // set by the settings page: asks before leaving with unsaved changes
  const leaveGuard = useRef<LeaveGuard | null>(null);
  const [nick, setNick] = useState<string | null>(null);
  // bumped when the settings close, so pages reload what may have changed
  const [settingsVersion, setSettingsVersion] = useState(0);
  const [auth, setAuth] = useState<"checking" | "login" | "authenticated" | "unavailable">(isWeb() ? "checking" : "authenticated");
  const [loginError, setLoginError] = useState("");
  const [password, setPassword] = useState("");
  const [loginBusy, setLoginBusy] = useState(false);
  const [passwordRequired, setPasswordRequired] = useState(false);
  const showLogin = useCallback(() => {
    setOv(null);
    setLoginError("");
    setPage("collaborate");
    setAuth("login");
  }, []);
  const connect = useCallback(async () => {
    setAuth("checking");
    try {
      const session = await webSession(true);
      setPasswordRequired(!!session.passwordRequired);
      setAuth(session.authenticated === false ? "login" : "authenticated");
    } catch {
      setAuth("unavailable");
    }
  }, []);
  const refresh = useCallback(async () => {
    const o = await ipc.overview();
    setOv(o);
    if (o.language && i18n.language !== o.language) i18n.changeLanguage(o.language);
    return o;
  }, [i18n]);
  useEffect(() => {
    if (!isWeb()) return;
    const unsubscribe = onAuthenticationRequired(showLogin);
    void connect();
    return unsubscribe;
  }, [connect, showLogin]);
  useEffect(() => {
    if (auth !== "authenticated") return;
    let active = true;
    refresh().then((o) => {
      if (!active) return;
      const hasDisabledTransferAccount = o.coordinator_joined && o.usenet_accounts?.some(
        (a) => a.enabled === false && a.role !== null && a.role !== "checker",
      );
      setSetup(!o.setup_complete && !hasDisabledTransferAccount);
    }).catch(() => {});
    const i = setInterval(() => { if (active) refresh().catch(() => {}); }, 2000);
    return () => { active = false; clearInterval(i); };
  }, [auth, refresh]);
  const joined = ov?.coordinator_joined;
  useEffect(() => {
    if (auth !== "authenticated") return;
    ipc.getConfig().then((c) => setNick(c.nick ?? null)).catch(() => {});
  }, [auth, joined, settingsVersion]);
  // Joining from the settings can complete the setup.
  useEffect(() => {
    if (ov?.setup_complete && setup) setSetup(false);
  }, [ov?.setup_complete, setup]);
  // Leaving the coordinator (from the settings) brings the setup back.
  useEffect(() => {
    if (ov && !ov.coordinator_joined && !setup) {
      setPage("collaborate");
      setSetup(true);
    }
  }, [ov, setup]);

  async function logIn(e: React.FormEvent) {
    e.preventDefault();
    setLoginBusy(true);
    setLoginError("");
    try {
      const session = await webLogin(password);
      setPassword("");
      setPasswordRequired(!!session.passwordRequired);
      setAuth("authenticated");
    } catch (error) {
      setLoginError(String(error));
    } finally {
      setLoginBusy(false);
    }
  }

  async function logOut() {
    try {
      await webLogout();
      showLogin();
    } catch {
      await connect();
    }
  }

  if (auth === "checking") return null;
  if (auth === "unavailable") return (
    <div className="flex min-h-screen items-center justify-center px-4 py-8">
      <Card className="space-y-4 p-6">
        <p role="alert">{t("web.connectionFailed")}</p>
        <Button onClick={connect}>{t("web.recheck")}</Button>
      </Card>
    </div>
  );
  if (auth === "login") return (
    <div className="flex min-h-screen items-center justify-center px-4 py-8">
      <Card className="w-full max-w-sm space-y-5 p-6">
        <div className="flex flex-col items-center text-center"><Logo size={40} /><h1 className="mt-4 text-xl font-semibold">{t("web.login")}</h1><p className="mt-1 text-sm text-muted">{t("web.loginText")}</p></div>
        <form className="space-y-4" onSubmit={logIn}>
          <Field label={t("web.password")}><PasswordInput autoFocus autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} /></Field>
          {loginError && <p role="alert" className="text-sm text-red-600">{loginError}</p>}
          <Button type="submit" loading={loginBusy} disabled={!password} className="w-full">{t("web.enter")}</Button>
        </form>
      </Card>
    </div>
  );
  if (!ov) return null;
  const go = (next: Page, target: FixTarget = null) => {
    const move = () => {
      // pages reload what the settings may have changed
      if (page === "settings" && next !== "settings") {
        setSettingsVersion((v) => v + 1);
        refresh().catch(() => {});
      }
      setFocus(target);
      setPage(next);
    };
    if (page === "settings" && next !== "settings" && leaveGuard.current) leaveGuard.current(move);
    else move();
  };
  const openSettings = (target: FixTarget = null) => go("settings", target);
  let body;
  if (page === "settings") body = <SettingsPage ov={ov} focus={focus} onRecheck={refresh} leaveGuard={leaveGuard} />;
  else if (page === "renamer" && !isWeb()) body = <MediaRenamer onSettings={openSettings} settingsVersion={settingsVersion} />;
  else if (page === "upload") body = <Upload ov={ov} onSettings={openSettings} onChanged={refresh} settingsVersion={settingsVersion} onRenamer={webUi() ? undefined : () => go("renamer")} />;
  else if (page === "catalog") body = <Catalog ov={ov} />;
  else if (page === "requests") body = <Requests />;
  else if (setup)
    body = (
      <Setup
        ov={ov}
        onRecheck={refresh}
        onDone={async () => {
          await refresh();
          setSetup(false);
        }}
      />
    );
  else body = <Dashboard ov={ov} onSettings={(target) => openSettings(target ?? null)} onChanged={refresh} />;
  return (
    <div className="flex h-screen overflow-hidden">
      <Sidebar page={page} onPage={go} ov={ov} nick={nick} onRecheck={refresh} onLogout={isWeb() && passwordRequired ? logOut : null} />
      <main className="min-w-0 flex-1 overflow-y-auto">
        <PoweroffBanner poweroffAt={ov.poweroff_at} onChanged={refresh} />
        {body}
      </main>
      {webUi() && <ServerPicker />}
    </div>
  );
}
