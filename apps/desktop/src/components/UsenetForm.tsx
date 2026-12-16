// Usenet account form shared by the setup and the settings.
import { useTranslation } from "react-i18next";
import { DEFAULT_GROUP, DEFAULT_SEGMENT, effectiveConnections, type UsenetProfile } from "../lib/ipc";
import { Field, Input, More, PasswordInput, Switch } from "./ui";

export interface UsenetDraft {
  host: string;
  port: number;
  tls: boolean;
  user: string;
  pass: string;
  conns: number;
  group: string;
  segmentKb: number;
}

export function draftFrom(p?: UsenetProfile | null): UsenetDraft {
  return {
    host: p?.host ?? "",
    port: p?.port ?? 563,
    tls: p?.tls ?? true,
    user: p?.username ?? "",
    pass: "",
    conns: p?.max_connections ?? 20,
    group: p?.newsgroups?.[0] ?? DEFAULT_GROUP,
    segmentKb: Math.round((p?.segment_size ?? DEFAULT_SEGMENT) / 1024),
  };
}

export function profileFrom(name: string, d: UsenetDraft, previous?: UsenetProfile | null): UsenetProfile {
  return {
    ...(previous ?? {}),
    name,
    host: d.host.trim(),
    port: d.port || 563,
    tls: d.tls,
    username: d.user.trim() || null,
    max_connections: effectiveConnections(d.conns),
    newsgroups: [d.group.trim() || DEFAULT_GROUP],
    segment_size: Math.max(1, Math.round(d.segmentKb || 700)) * 1024,
    ca_pem: previous?.ca_pem ?? null,
  };
}

export function draftMissing(d: UsenetDraft, passKept: boolean): boolean {
  return !d.host.trim() || !d.user.trim() || (!d.pass && !passKept);
}

export function UsenetForm({
  value,
  onChange,
  passKept = false,
  showGroup = false,
  showConnections = true,
  hidePassword = false,
}: {
  value: UsenetDraft;
  onChange: (d: UsenetDraft) => void;
  passKept?: boolean;
  showGroup?: boolean;
  showConnections?: boolean;
  hidePassword?: boolean;
}) {
  const { t } = useTranslation();
  const set = (p: Partial<UsenetDraft>) => onChange({ ...value, ...p });
  return (
    <div className="@container space-y-4">
      <Field label={t("usenet.host")}>
        <Input value={value.host} onChange={(e) => set({ host: e.target.value })} placeholder={t("usenet.hostPh")} autoCapitalize="off" spellCheck={false} />
      </Field>
      <div className={`grid gap-4 ${hidePassword ? "" : "@md:grid-cols-2"}`}>
        <Field label={t("usenet.user")}>
          <Input value={value.user} onChange={(e) => set({ user: e.target.value })} autoCapitalize="off" autoComplete="off" spellCheck={false} />
        </Field>
        {!hidePassword && <Field label={t("usenet.pass")}>
          <PasswordInput value={value.pass} onChange={(e) => set({ pass: e.target.value })} placeholder={passKept ? t("usenet.passKept") : ""} />
        </Field>}
      </div>
      {showConnections && (
        <div className="max-w-48">
          <Field label={t("usenet.accountConns")}>
            <Input type="number" min={1} max={100} value={value.conns} onChange={(e) => set({ conns: Number(e.target.value) })} />
          </Field>
        </div>
      )}
      <More label={t("usenet.more")}>
        <div className="grid gap-4 sm:grid-cols-[8rem_1fr]">
          <Field label={t("usenet.port")}>
            <Input type="number" min={1} max={65535} value={value.port} onChange={(e) => set({ port: Number(e.target.value) })} />
          </Field>
          <div className="pt-6">
            <Switch checked={value.tls} onChange={(tls) => set({ tls, port: tls ? (value.port === 119 ? 563 : value.port) : value.port === 563 ? 119 : value.port })} label={t("usenet.tls")} hint={t("usenet.tlsHint")} />
          </div>
        </div>
        {showGroup && (
          <div className="grid gap-4 sm:grid-cols-[1fr_8rem]">
            <Field label={t("usenet.group")}>
              <Input value={value.group} onChange={(e) => set({ group: e.target.value })} spellCheck={false} />
            </Field>
            <Field label={t("usenet.segment")}>
              <Input type="number" min={1} max={16384} value={value.segmentKb} onChange={(e) => set({ segmentKb: Number(e.target.value) })} />
            </Field>
          </div>
        )}
      </More>
    </div>
  );
}
