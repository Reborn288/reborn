// TMDB / TheTVDB keys, shared by the media renamer and the «Subir» tab.
// Write-only: the UI only learns whether each key is saved. Without a keyring
// (Docker) they are read from environment variables instead.
import { KeyRound, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, Field, PasswordInput, Section } from "./ui";
import EnvSecretHelp from "./EnvSecretHelp";
import { isWeb, renamer, uploadRenamer, type RenamerState } from "../lib/ipc";

// The web server only serves the «Subir» side of the renamer.
const keysApi = () => (isWeb() ? uploadRenamer : renamer);

type Keys = RenamerState["keys"];

function KeyField({ kind, label, hint, saved, onKeys }: { kind: keyof Keys; label: string; hint?: string; saved: boolean; onKeys: (k: Keys) => void }) {
  const { t } = useTranslation();
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function save(v: string) {
    setBusy(true);
    setError(null);
    try {
      onKeys((await keysApi().setKey(kind, v)).keys);
      setValue("");
    } catch (e) {
      const text = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
      setError(text === "invalid_key" ? t("renamer.keys.invalid") : text);
    } finally {
      setBusy(false);
    }
  }
  return (
    <Field label={label} hint={saved ? t("renamer.keys.kept") : hint} error={error}>
      <div className="flex gap-2">
        <div className="flex-1">
          <PasswordInput value={value} onChange={(e) => setValue(e.target.value)} placeholder={saved ? "••••••••" : ""} />
        </div>
        <Button variant="secondary" loading={busy} disabled={!value.trim()} onClick={() => save(value)}>
          {t("renamer.keys.save")}
        </Button>
        {saved && <Button variant="ghost" disabled={busy} onClick={() => save("")} aria-label={t("renamer.keys.removeKey")} icon={<Trash2 size={16} />} />}
      </div>
    </Field>
  );
}

export function MetadataKeys({ open, headless = false, onRecheck }: { open: boolean; headless?: boolean; onRecheck?: () => Promise<unknown> }) {
  const { t } = useTranslation();
  const [keys, setKeys] = useState<Keys | null>(null);
  const load = () => keysApi().state().then((s) => setKeys(s.keys));
  useEffect(() => {
    if (open) load().catch(() => {});
  }, [open]);
  if (!keys) return null;
  if (headless) {
    const recheck = async () => {
      await onRecheck?.();
      await load();
    };
    return (
      <Section title={t("renamer.keys.title")} icon={<KeyRound size={16} />}>
        <p className="text-xs text-muted">{t("renamer.keys.text")}</p>
        <p className="text-sm">{t("renamer.keys.tmdb")}: {keys.tmdb ? t("renamer.keys.kept") : "—"}</p>
        {!keys.tmdb && <EnvSecretHelp name="REBORN_MEDIA_RENAMER_TMDB_API_KEY_FILE" onRecheck={recheck} />}
        <p className="text-sm">{t("renamer.keys.tvdb")}: {keys.tvdb ? t("renamer.keys.kept") : "—"}</p>
        {!keys.tvdb && <EnvSecretHelp name="REBORN_MEDIA_RENAMER_TVDB_API_KEY_FILE" onRecheck={recheck} />}
      </Section>
    );
  }
  return (
    <Section title={t("renamer.keys.title")} icon={<KeyRound size={16} />}>
      <p className="text-xs text-muted">{t("renamer.keys.text")}</p>
      <KeyField kind="tmdb" label={t("renamer.keys.tmdb")} hint={t("renamer.keys.tmdbHint")} saved={keys.tmdb} onKeys={setKeys} />
      <KeyField kind="tvdb" label={t("renamer.keys.tvdb")} hint={t("renamer.keys.tvdbHint")} saved={keys.tvdb} onKeys={setKeys} />
      <KeyField kind="tvdb_pin" label={t("renamer.keys.pin")} saved={keys.tvdb_pin} onKeys={setKeys} />
    </Section>
  );
}
