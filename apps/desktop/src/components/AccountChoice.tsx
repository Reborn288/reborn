// Where jobs come from and which upload account posts them.
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ipc, roleUploads, type Overview, type WorkerConfig } from "../lib/ipc";
import { Field, Section } from "./ui";

export default function AccountChoice({ ov, onChanged, disabled }: { ov: Overview; onChanged: () => Promise<unknown>; disabled?: boolean }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [cfg, setCfg] = useState<WorkerConfig | null>(null);
  const all = ov.usenet_accounts ?? [];
  const list = all.filter((a) => a.enabled !== false && a.role != null && a.role !== "checker");
  const uploaders = list.filter((a) => roleUploads(a.role));
  const readers = list.filter((a) => a.role === "download" || a.role === "both");
  const signature = all.map((a) => `${a.name}:${a.role}:${a.enabled !== false}`).join("|") + `|${ov.source}`;
  useEffect(() => {
    ipc.getConfig().then(setCfg).catch(() => {});
  }, [signature]);
  if (!cfg) return null;

  // «Origen»: AllDebrid, a Usenet download account (the preferred one; the
  // others still fill in missing articles) or both kinds of job.
  const usenetOptions = readers.length ? readers.map((a) => ({ value: `usenet:${a.name}`, label: `Usenet · ${a.host || a.name}` })) : [{ value: "usenet:", label: t("accounts.choose.usenet") }];
  const sourceOptions = [
    ...(ov.alldebrid_configured ? [{ value: "alldebrid", label: "AllDebrid" }] : []),
    ...usenetOptions,
    ...(ov.alldebrid_configured || cfg.source == null ? [{ value: "both", label: t("accounts.choose.both") }] : []),
  ];
  const preferred = cfg.source_usenet_profile && readers.some((a) => a.name === cfg.source_usenet_profile) ? cfg.source_usenet_profile : readers[0]?.name ?? "";
  const sourceValue = cfg.source == null ? "both" : cfg.source === "alldebrid" ? "alldebrid" : `usenet:${preferred}`;
  const chosenUpload = uploaders.some((a) => a.name === cfg.collaborate_upload_profile) ? cfg.collaborate_upload_profile! : "";

  async function change(edit: (c: WorkerConfig) => WorkerConfig) {
    setBusy(true);
    setError(false);
    try {
      const current = await ipc.getConfig();
      // Roles inferred from old configs follow `source_usenet_profile`:
      // write them down so a new choice does not change what an account does.
      const roles = new Map(all.map((a) => [a.name, a.role]));
      const fixed = { ...current, usenet_profiles: current.usenet_profiles.map((p) => (p.role ? p : { ...p, role: roles.get(p.name) ?? null })) };
      const next = edit(fixed);
      await ipc.saveConfig(next, true);
      setCfg(next);
      await onChanged();
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }

  function chooseSource(v: string) {
    change((c) => {
      if (v === "alldebrid") return { ...c, source: "alldebrid" };
      if (v === "both") return { ...c, source: null };
      const name = v.slice("usenet:".length);
      return { ...c, source: "usenet", source_usenet_profile: name || c.source_usenet_profile || null };
    });
  }

  const select = "h-10 w-full rounded-xl border border-line bg-field px-3 text-sm text-ink focus:border-violet-500 focus:outline-none disabled:opacity-60";
  return (
    <Section title={t("accounts.choose.title")}>
      <Field label={t("accounts.choose.source")}>
        <select aria-label={t("accounts.choose.source")} value={sourceValue} disabled={busy || disabled} onChange={(e) => chooseSource(e.target.value)} className={select}>
          {sourceOptions.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
        </select>
      </Field>
      <Field label={t("accounts.choose.postWith")}>
        <select
          aria-label={t("accounts.choose.postWith")}
          value={chosenUpload}
          disabled={busy || disabled || uploaders.length === 0}
          onChange={(e) => {
            const name = e.target.value || null;
            change((c) => ({ ...c, collaborate_upload_profile: name }));
          }}
          className={select}
        >
          {uploaders.length !== 1 && <option value="">{t("accounts.choose.allUploads", { n: uploaders.length })}</option>}
          {uploaders.map((a) => <option key={a.name} value={a.name}>{a.host || a.name}</option>)}
        </select>
      </Field>
      {disabled && <p className="text-xs text-muted">{t("accounts.choose.saveFirst")}</p>}
      {error && <p className="text-xs text-red-600 dark:text-red-400">{t("accounts.choose.error")}</p>}
    </Section>
  );
}
