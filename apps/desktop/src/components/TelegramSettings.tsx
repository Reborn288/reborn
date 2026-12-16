// Ajustes → Telegram: the user's own Telegram app (api_id/api_hash from
// my.telegram.org) and the linked account (QR, or phone + code, plus the
// two-step password). Acts at once: it is not part of the settings draft.
import { ExternalLink, LogOut, QrCode, Send, Smartphone } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { openExternal, telegram, type TelegramLogin, type TelegramStatus } from "../lib/ipc";
import { Button, Field, Input, More, Notice, PasswordInput, Section } from "./ui";

const QR_POLL_MS = 3000;

/** Translated text of a Telegram error code. */
export function useTelegramError() {
  const { t } = useTranslation();
  return useCallback((e: unknown) => {
    const code = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
    return t(`telegram.err.${code}`, { defaultValue: t("telegram.err.telegram_error") });
  }, [t]);
}

export default function TelegramSettings({ onChange }: { onChange?: () => void }) {
  const { t } = useTranslation();
  const tgError = useTelegramError();
  const [status, setStatus] = useState<TelegramStatus | null>(null);
  const [apiId, setApiId] = useState("");
  const [apiHash, setApiHash] = useState("");
  const [editApi, setEditApi] = useState(false);
  const [login, setLogin] = useState<TelegramLogin | null>(null);
  const [tab, setTab] = useState<"qr" | "phone">("qr");
  const [phone, setPhone] = useState("");
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ tone: "good" | "bad"; text: string } | null>(null);
  const loginRef = useRef<TelegramLogin | null>(null);
  loginRef.current = login;

  const refresh = useCallback(() => telegram.status().then(setStatus).catch(() => setStatus({ api_configured: false, api_id: null, linked: false, account: null })), []);
  useEffect(() => { refresh(); }, [refresh]);
  // leaving the settings stops a login in progress
  useEffect(() => () => { if (loginRef.current && loginRef.current.step !== "done") telegram.loginCancel().catch(() => {}); }, []);

  const step = useCallback(async (f: () => Promise<TelegramLogin>) => {
    setBusy(true);
    setMsg(null);
    try {
      const next = await f();
      if (next.step === "done") {
        setLogin(null);
        setCode("");
        setPassword("");
        await refresh();
        onChange?.();
      } else {
        setLogin(next);
        if (next.step === "password" && next.wrong) {
          setPassword("");
          setMsg({ tone: "bad", text: t("telegram.wrongPassword") });
        }
      }
    } catch (e) {
      setMsg({ tone: "bad", text: tgError(e) });
    } finally {
      setBusy(false);
    }
  }, [onChange, refresh, t, tgError]);

  // the QR code renews itself and the login finishes when it is scanned
  useEffect(() => {
    if (login?.step !== "qr") return;
    const i = setInterval(() => {
      telegram.loginQr().then((next) => {
        if (next.step === "done") { setLogin(null); refresh(); onChange?.(); }
        else setLogin(next);
      }).catch((e) => setMsg({ tone: "bad", text: tgError(e) }));
    }, QR_POLL_MS);
    return () => clearInterval(i);
  }, [login?.step, onChange, refresh, tgError]);

  async function saveApi() {
    const id = Number(apiId.trim());
    if (!Number.isInteger(id) || id <= 0 || !/^[0-9a-fA-F]{32}$/.test(apiHash.trim())) {
      setMsg({ tone: "bad", text: t("telegram.err.telegram_api_invalid") });
      return;
    }
    setBusy(true);
    setMsg(null);
    try {
      await telegram.setApi(id, apiHash.trim());
      setApiHash("");
      setEditApi(false);
      await refresh();
    } catch (e) {
      setMsg({ tone: "bad", text: tgError(e) });
    } finally {
      setBusy(false);
    }
  }

  async function act(f: () => Promise<unknown>, done?: string) {
    setBusy(true);
    setMsg(null);
    try {
      await f();
      setLogin(null);
      await refresh();
      onChange?.();
      if (done) setMsg({ tone: "good", text: done });
    } catch (e) {
      setMsg({ tone: "bad", text: tgError(e) });
    } finally {
      setBusy(false);
    }
  }

  function cancelLogin() {
    setLogin(null);
    setMsg(null);
    telegram.loginCancel().catch(() => {});
  }

  if (!status) return null;
  const name = status.account ? (status.account.username ? `${status.account.name} (@${status.account.username})` : status.account.name) : null;

  return (
    <Section title={t("telegram.title")} icon={<Send size={16} />}>
      <div className="space-y-3">
        {status.linked ? (
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm">{name ? t("telegram.linked", { name }) : t("telegram.linkedNoName")}</p>
            <Button variant="secondary" icon={<LogOut size={14} />} onClick={() => act(() => telegram.logout(), t("telegram.unlinked"))} loading={busy}>{t("telegram.unlink")}</Button>
          </div>
        ) : (
          <p className="text-xs text-muted">{t("telegram.intro")}</p>
        )}

        {(!status.api_configured || editApi) && (
          <div className="space-y-3">
            <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,2fr)] gap-2">
              <Field label={t("telegram.apiId")}><Input inputMode="numeric" value={apiId} onChange={(e) => setApiId(e.target.value)} placeholder="1234567" /></Field>
              <Field label={t("telegram.apiHash")}><PasswordInput value={apiHash} onChange={(e) => setApiHash(e.target.value)} placeholder="0123456789abcdef…" /></Field>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <button type="button" className="inline-flex items-center gap-1 text-xs font-medium text-violet-700 hover:underline dark:text-violet-300" onClick={() => openExternal("https://my.telegram.org/apps")}>
                <ExternalLink size={12} />{t("telegram.openSite")}
              </button>
              <div className="flex gap-2">
                {editApi && <Button variant="ghost" onClick={() => setEditApi(false)} disabled={busy}>{t("telegram.cancel")}</Button>}
                <Button onClick={saveApi} loading={busy} disabled={!apiId.trim() || !apiHash.trim()}>{t("telegram.saveApi")}</Button>
              </div>
            </div>
          </div>
        )}

        {status.api_configured && !status.linked && !editApi && (
          login ? (
            <LoginFlow login={login} tab={tab} busy={busy}
              phone={phone} setPhone={setPhone} code={code} setCode={setCode} password={password} setPassword={setPassword}
              onPhone={() => step(() => telegram.loginPhone(phone))}
              onCode={() => step(() => telegram.loginCode(code))}
              onPassword={() => step(() => telegram.loginPassword(password))}
              onCancel={cancelLogin} />
          ) : (
            <div className="space-y-2">
              <div className="inline-flex rounded-xl border border-line bg-field p-0.5 text-xs" role="tablist">
                {(["qr", "phone"] as const).map((k) => (
                  <button key={k} type="button" role="tab" aria-selected={tab === k} onClick={() => setTab(k)}
                    className={`inline-flex items-center gap-1 rounded-lg px-3 py-1.5 font-medium ${tab === k ? "bg-card text-ink shadow-card" : "text-muted hover:text-ink"}`}>
                    {k === "qr" ? <QrCode size={13} /> : <Smartphone size={13} />}{t(k === "qr" ? "telegram.qrTab" : "telegram.phoneTab")}
                  </button>
                ))}
              </div>
              {tab === "qr" ? (
                <Button className="w-full" icon={<QrCode size={14} />} onClick={() => step(() => telegram.loginQr())} loading={busy}>{t("telegram.link")}</Button>
              ) : (
                <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); step(() => telegram.loginPhone(phone)); }}>
                  <Field label={t("telegram.phone")}><Input type="tel" autoComplete="tel" value={phone} onChange={(e) => setPhone(e.target.value)} placeholder="+34 600 000 000" /></Field>
                  <Button type="submit" className="w-full" loading={busy} disabled={!phone.trim()}>{t("telegram.sendCode")}</Button>
                </form>
              )}
            </div>
          )
        )}

        {msg && <Notice tone={msg.tone}>{msg.text}</Notice>}

        {status.api_configured && !editApi && (
          <More label={t("telegram.apiKept", { id: status.api_id ?? "" })}>
            <div className="mt-2 space-y-2">
              <p className="text-xs text-muted">{t("telegram.privacy")}</p>
              <div className="flex flex-wrap gap-2">
                <Button variant="secondary" onClick={() => { setEditApi(true); setApiId(String(status.api_id ?? "")); }} disabled={busy}>{t("telegram.changeApi")}</Button>
                <Button variant="ghost" onClick={() => act(() => telegram.forget())} disabled={busy}>{t("telegram.forget")}</Button>
              </div>
            </div>
          </More>
        )}
      </div>
    </Section>
  );
}

function LoginFlow(p: {
  login: TelegramLogin; tab: "qr" | "phone"; busy: boolean;
  phone: string; setPhone: (v: string) => void; code: string; setCode: (v: string) => void; password: string; setPassword: (v: string) => void;
  onPhone: () => void; onCode: () => void; onPassword: () => void; onCancel: () => void;
}) {
  const { t } = useTranslation();
  const { login } = p;
  const cancel = <Button variant="ghost" type="button" onClick={p.onCancel} disabled={p.busy}>{t("telegram.cancel")}</Button>;
  if (login.step === "qr") {
    return (
      <div className="space-y-2 text-center">
        {/* generated by the app from the tg://login URL, no external content */}
        <div className="mx-auto w-56 rounded-xl bg-white p-2" aria-label={t("telegram.qrTab")} dangerouslySetInnerHTML={{ __html: login.svg }} />
        <p className="text-xs text-muted">{t("telegram.qrHint")}</p>
        <div className="flex justify-center">{cancel}</div>
      </div>
    );
  }
  if (login.step === "code") {
    return (
      <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); p.onCode(); }}>
        <Field label={t("telegram.code")}><Input inputMode="numeric" autoComplete="one-time-code" autoFocus value={p.code} onChange={(e) => p.setCode(e.target.value)} placeholder="12345" /></Field>
        <div className="flex justify-end gap-2">{cancel}<Button type="submit" loading={p.busy} disabled={!p.code.trim()}>{t("telegram.confirm")}</Button></div>
      </form>
    );
  }
  if (login.step === "password") {
    return (
      <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); p.onPassword(); }}>
        <Field label={t("telegram.password")} hint={login.hint ? t("telegram.passwordHint", { hint: login.hint }) : undefined}>
          <PasswordInput autoFocus value={p.password} onChange={(e) => p.setPassword(e.target.value)} />
        </Field>
        <div className="flex justify-end gap-2">{cancel}<Button type="submit" loading={p.busy} disabled={!p.password}>{t("telegram.confirm")}</Button></div>
      </form>
    );
  }
  return null;
}
