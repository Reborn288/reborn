// Joining the coordinator from the settings (same enrollment as the setup's
// last step). Without an origin the worker does not start, so joining only
// enrolls this computer: it gets no jobs until an origin is set up.
import { useState } from "react";
import { useTranslation } from "react-i18next";
import EnvSecretHelp from "./EnvSecretHelp";
import { Button, Field, Input, More, Notice, PasswordInput } from "./ui";
import { explain } from "../lib/errors";
import { ipc, normalizeNick, type Overview } from "../lib/ipc";

export function CoordinatorJoin({ ov, nick, headless = false, onJoined }: { ov: Overview; nick: string; headless?: boolean; onJoined: () => Promise<unknown> }) {
  const { t } = useTranslation();
  const [url, setUrl] = useState(ov.coordinator_url ?? ov.default_coordinator_url ?? "https://");
  const [token, setToken] = useState("");
  const [consent, setConsent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ tone: "good" | "bad"; text: string } | null>(null);

  async function join() {
    const n = normalizeNick(nick);
    if (n === undefined) return setMsg({ tone: "bad", text: t("err.nick") });
    if (n === null) return setMsg({ tone: "bad", text: t("err.nickMissing") });
    setBusy(true);
    setMsg(null);
    try {
      // the nick goes with the enrollment, like in the setup
      const cfg = await ipc.getConfig();
      await ipc.saveConfig({ ...cfg, nick: n });
      await ipc.join(url.trim(), headless ? "" : token.trim(), n, consent);
      setToken("");
      setMsg({ tone: "good", text: t("coordJoin.joined") });
      await onJoined();
    } catch (e) {
      setMsg({ tone: "bad", text: t(`err.${explain(e, "coordinator").key}`) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-3">
      <p className="text-xs text-muted">{t("coordJoin.text")}</p>
      {headless ? (
        <EnvSecretHelp name="REBORN_COORDINATOR_TOKEN_FILE" onRecheck={onJoined} coordinator />
      ) : (
        <Field label={t("setup.token.token")}>
          <PasswordInput value={token} onChange={(e) => setToken(e.target.value)} />
        </Field>
      )}
      <More label={t("setup.token.advanced")} defaultOpen={!ov.default_coordinator_url && !ov.coordinator_url}>
        <Field label={t("setup.token.coordinator")}>
          <Input value={url} onChange={(e) => setUrl(e.target.value)} spellCheck={false} autoCapitalize="off" />
        </Field>
      </More>
      <label className="flex cursor-pointer items-start gap-3 text-sm">
        <input type="checkbox" checked={consent} onChange={(e) => setConsent(e.target.checked)} className="mt-0.5 h-4 w-4 accent-violet-600" />
        <span className="text-muted">{t("coordJoin.consent")}</span>
      </label>
      {msg && <Notice tone={msg.tone}>{msg.text}</Notice>}
      <Button variant="secondary" loading={busy} disabled={(!headless && !token.trim()) || !consent || !url.trim().startsWith("http")} onClick={join}>
        {t("coordJoin.join")}
      </Button>
    </div>
  );
}
