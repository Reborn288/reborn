// «La red Reborn»: what everyone does together, the champions with your place
// between the ones above and below, and who is uploading fastest right now.
import { ArrowUp, CheckCircle2, Clock, Crown, Package, Radio, TrendingUp, Trophy, Upload, Users } from "lucide-react";
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { aroundYou, uploadingNow, type Person, type Rank } from "../lib/community";
import { formatBytes, formatSpeed, ipc, type CommunityOverview } from "../lib/ipc";
import Modal from "./Modal";
import { Button, Card } from "./ui";

/** Rows of each card: the same height side by side, without gaps. */
const PLACES = 5;
const FASTEST = 6;

const FACES = ["bg-violet-300", "bg-emerald-300", "bg-orange-300", "bg-pink-300", "bg-sky-300", "bg-amber-300"];

function Face({ name, size = "h-8 w-8 text-sm" }: { name: string; size?: string }) {
  const sum = [...name].reduce((a, c) => a + c.charCodeAt(0), 0);
  return <span className={`flex shrink-0 items-center justify-center rounded-full font-bold uppercase text-slate-900 ${size} ${FACES[sum % FACES.length]}`}>{name.slice(0, 1)}</span>;
}

export default function Community() {
  const { t, i18n } = useTranslation();
  const [c, setC] = useState<CommunityOverview | null>(null);
  const [modal, setModal] = useState<"rank" | "online" | null>(null);
  useEffect(() => {
    let alive = true;
    const load = () => ipc.community().then((v) => alive && setC(v)).catch(() => {});
    load();
    const i = setInterval(load, 15000);
    return () => {
      alive = false;
      clearInterval(i);
    };
  }, []);
  if (!c?.enabled) return null;

  const name = (p: { nick: string | null }) => p.nick ?? t("dash.anon");
  const n = (v: number) => v.toLocaleString(i18n.language);
  // the coordinator sends the top positions in order and, when you are lower
  // down, your own row last
  const me = c.ranking.find((r) => r.you);
  const top = c.ranking.filter((r, i) => r.position === i + 1);
  const pinned = me && !top.includes(me) ? me : null;
  const places = aroundYou(c.ranking, PLACES);
  // the closest place above yours the coordinator sent (the 50th, further down)
  const above = me ? [...c.ranking].reverse().find((r) => r.position < me.position) : undefined;
  const uploading = uploadingNow(c.online);
  const mine = uploading.findIndex((p) => p.you);
  // your own row takes the last place when you are not among the first ones
  const apart = mine >= FASTEST;
  const first = uploading.slice(0, apart ? FASTEST - 1 : FASTEST);
  const { pending } = c.catalog;

  return (
    <>
      <div className="mt-1 flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-lg font-bold tracking-tight">{t("dash.network")}</h2>
        <span className="text-xs text-muted">{t("dash.networkHint")}</span>
      </div>
      <Card className="overflow-hidden p-0!">
        <div className="grid grid-cols-2 items-center gap-4 p-5 sm:grid-cols-3 lg:grid-cols-5">
          <Figure icon={<Upload size={17} />} tint="bg-orange-500/25 text-orange-300" value={formatSpeed(c.upload_bytes_per_sec)} label={t("dash.now")} />
          <Figure icon={<Package size={17} />} tint="bg-violet-500/25 text-violet-300" value={formatBytes(c.total_bytes_uploaded)} label={t("dash.uploaded")} />
          <Figure icon={<Users size={17} />} tint="bg-emerald-500/25 text-emerald-300" value={n(uploading.length)} label={t("dash.uploading")} />
          <Figure icon={<CheckCircle2 size={17} />} tint="bg-purple-500/25 text-purple-300" value={n(c.total_jobs_completed)} label={t("dash.completed")} />
          <Figure icon={<Clock size={17} />} tint="bg-violet-500/25 text-violet-300" value={n(pending)} label={t("dash.queued")} />
        </div>
        {c.upload_bytes_per_sec > 0 && (
          <div className="flex flex-wrap items-center gap-x-8 gap-y-2 border-t border-line bg-field/50 px-5 py-3 text-sm text-muted">
            <span className="flex w-full items-center gap-2 lg:mr-auto lg:w-auto"><TrendingUp size={16} className="shrink-0 text-orange-400" />{t("dash.pace")}</span>
            <span><b className="mr-1.5 text-base tabular-nums text-ink">{formatBytes(c.upload_bytes_per_sec * 3600)}</b>{t("dash.perHour")}</span>
            <span><b className="mr-1.5 text-base tabular-nums text-ink">{formatBytes(c.upload_bytes_per_sec * 86400)}</b>{t("dash.perDay")}</span>
            <span><b className="mr-1.5 text-base tabular-nums text-ink">{formatBytes(c.upload_bytes_per_sec * 7 * 86400)}</b>{t("dash.perWeek")}</span>
          </div>
        )}
      </Card>

      <div className="grid gap-4 lg:grid-cols-2">
        {top.length > 0 && (
          <Card className="flex flex-col overflow-hidden p-0!">
            <Title icon={<Trophy size={16} className="text-amber-300" />} text={t("dash.champions")}>
              <Button variant="secondary" className="h-8 shrink-0 whitespace-nowrap px-3 text-xs" onClick={() => setModal("rank")}>{t("dash.seeRanking")}</Button>
            </Title>
            <div className="mx-auto flex w-full max-w-sm items-end justify-center gap-2 px-4 pt-3">
              {[top[1], top[0], top[2]].map((r) => r && <Step key={r.position} r={r} name={name(r)} />)}
            </div>
            {(me || places.length > 0) && (
              <div className="flex flex-1 flex-col border-t border-line px-4 py-3">
                <div className="mb-1 text-xs font-semibold text-muted">{t(me ? "dash.yourPlace" : "dash.nextPlaces")}</div>
                <ol className="flex flex-1 flex-col">
                  {places.map((r, i) => {
                    const skipped = i > 0 ? r.position - places[i - 1].position - 1 : 0;
                    const lead = me ? r.bytes_uploaded - me.bytes_uploaded : 0;
                    return (
                      <Fragment key={r.position}>
                        {skipped > 0 && <li className="py-0.5 pl-2 text-xs text-muted">⋮ <span className="ml-4">{t("dash.skipped", { n: skipped })}</span></li>}
                        <Near r={r} name={name(r)} note={!me || r.you ? undefined : lead >= 0 ? t("dash.ahead", { size: formatBytes(lead) }) : t("dash.behind", { size: formatBytes(-lead) })} />
                      </Fragment>
                    );
                  })}
                </ol>
                {me && above ? (
                  <div className="mt-2">
                    <div className="h-2 overflow-hidden rounded-full bg-field"><div className="h-full rounded-full bg-orange-500" style={{ width: `${Math.min(100, (me.bytes_uploaded / above.bytes_uploaded) * 100)}%` }} /></div>
                    <p className="mt-1 text-xs text-muted">{t("dash.goal", { size: formatBytes(above.bytes_uploaded - me.bytes_uploaded), n: above.position })}</p>
                  </div>
                ) : <p className="mt-2 text-xs text-muted">{t(me ? "dash.first" : "dash.notRanked")}</p>}
              </div>
            )}
          </Card>
        )}
        <Card className="flex flex-col overflow-hidden p-0!">
          <Title icon={<Radio size={16} className="text-emerald-400" />} text={t("dash.whoNow")}>
            {uploading.length > 0 && <Button variant="secondary" className="h-8 shrink-0 whitespace-nowrap px-3 text-xs" onClick={() => setModal("online")}>{t("dash.seeAll", { n: uploading.length })}</Button>}
          </Title>
          {uploading.length === 0 && <p className="flex flex-1 items-center justify-center px-4 py-8 text-sm text-muted">{t("dash.nobody")}</p>}
          <ol className={"flex flex-col divide-y divide-line " + (uploading.length >= PLACES ? "flex-1 [&>li:not([data-gap])]:flex-1" : "")}>
            {first.map((p, i) => <Live key={liveKey(p, i)} p={p} place={i + 1} name={name(p)} />)}
            {apart && (
              <>
                <li data-gap className="px-4 py-1 text-center text-xs text-muted">{t("dash.gap", { speed: formatSpeed(first[first.length - 1].upload_bytes_per_sec - uploading[mine].upload_bytes_per_sec), n: first.length })}</li>
                <Live p={uploading[mine]} place={mine + 1} name={name(uploading[mine])} />
              </>
            )}
          </ol>
        </Card>
      </div>

      {modal === "rank" && (
        <Modal title={t("dash.champions")} onClose={() => setModal(null)}>
          <ol className="divide-y divide-line">
            {top.map((r) => <Row key={r.position} r={r} name={name(r)} />)}
            {pinned && (
              <>
                <li className="py-1 text-center text-xs text-muted" aria-hidden>…</li>
                <Row r={pinned} name={name(pinned)} />
              </>
            )}
          </ol>
        </Modal>
      )}
      {modal === "online" && (
        <Modal title={t("dash.whoNow")} onClose={() => setModal(null)}>
          <ol className="divide-y divide-line">
            {uploading.map((p, i) => <Live key={liveKey(p, i)} p={p} place={i + 1} name={name(p)} />)}
          </ol>
        </Modal>
      )}
    </>
  );
}

function Figure({ icon, tint, value, label }: { icon: ReactNode; tint: string; value: string; label: string }) {
  return (
    <div className="flex items-center gap-2.5">
      <span className={`flex h-9 w-9 shrink-0 items-center justify-center rounded-xl ${tint}`}>{icon}</span>
      <div>
        <div className="text-base font-bold leading-tight tabular-nums">{value}</div>
        <div className="text-xs text-muted">{label}</div>
      </div>
    </div>
  );
}

function Title({ icon, text, children }: { icon: ReactNode; text: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3 min-h-14 border-b border-line px-4 py-3">
      <h3 className="flex items-center gap-2 text-sm font-bold">{icon}{text}</h3>
      {children}
    </div>
  );
}

const STEP: Record<number, string> = {
  1: "h-12 border-amber-300 text-amber-300 bg-amber-300/15",
  2: "h-9 border-slate-300 text-slate-300 bg-slate-300/10",
  3: "h-7 border-orange-400 text-orange-400 bg-orange-400/10",
};

function Step({ r, name }: { r: Rank; name: string }) {
  return (
    <div className="flex min-w-0 flex-1 flex-col items-center gap-1">
      {r.position === 1 && <Crown size={20} className="text-amber-300" fill="currentColor" />}
      <Face name={name} size={r.position === 1 ? "h-11 w-11 text-base" : "h-9 w-9 text-sm"} />
      <span className="max-w-full truncate text-xs font-bold">{name}</span>
      <span className="text-xs text-muted">{formatBytes(r.bytes_uploaded)}</span>
      <div className={`flex w-full items-start justify-center rounded-t-xl border-t-2 pt-1 text-base font-bold ${STEP[r.position]}`}>{r.position}º</div>
    </div>
  );
}

/** Nicks are unique; people without one are told apart by their place. */
const liveKey = (p: Person, i: number) => p.nick ?? `#${i}`;

function Near({ r, name, note }: { r: Rank; name: string; note?: string }) {
  return (
    <li className={"flex min-h-9 flex-1 items-center gap-2.5 rounded-lg px-2 py-1.5 text-sm " + (r.you ? "bg-violet-500/15" : "")}>
      <span className="w-6 text-center text-muted tabular-nums">{r.position}</span>
      <Face name={name} size="h-6 w-6 text-xs" />
      <span className="flex min-w-0 flex-1 flex-wrap items-baseline justify-between gap-x-2">
        <span className="max-w-full truncate font-semibold">{name}</span>
        {note && <span className="text-xs text-muted">{note}</span>}
      </span>
      <span className="w-20 text-right font-semibold tabular-nums">{formatBytes(r.bytes_uploaded)}</span>
    </li>
  );
}

function Row({ r, name }: { r: Rank; name: string }) {
  const { t } = useTranslation();
  return (
    <li className={`flex items-center gap-3 px-5 py-2.5 text-sm ${r.you ? "bg-violet-500/15" : ""}`}>
      <span className="w-7 text-center font-semibold tabular-nums text-muted">{r.position <= 3 ? ["🥇", "🥈", "🥉"][r.position - 1] : r.position}</span>
      <Face name={name} size="h-7 w-7 text-xs" />
      <span className="min-w-0 flex-1 truncate font-semibold">
        {name}
        {r.you && <span className="ml-1.5 text-xs font-normal text-violet-400">({t("dash.you")})</span>}
      </span>
      <span className="text-xs text-muted">{t("dash.jobs", { n: r.jobs_completed })}</span>
      <span className="w-20 text-right font-semibold tabular-nums">{formatBytes(r.bytes_uploaded)}</span>
    </li>
  );
}

function Live({ p, place, name }: { p: Person; place: number; name: string }) {
  const { t } = useTranslation();
  const up = p.uploads[0];
  const what = up ? `${up.title ?? "…"}${p.uploads.length > 1 ? ` +${p.uploads.length - 1}` : ""}` : t("dash.between");
  const percent = up && up.bytes_total > 0 ? Math.min(100, Math.floor((up.bytes_confirmed / up.bytes_total) * 100)) : null;
  return (
    <li className={`flex items-center gap-3 px-4 py-2.5 ${p.you ? "bg-violet-500/15" : ""}`}>
      <span className="w-5 text-center text-sm font-bold tabular-nums text-muted">{place}</span>
      <Face name={name} />
      <div className="min-w-0 flex-1">
        <div className="flex justify-between gap-2 text-sm"><b className="truncate">{name}{p.you && <span className="ml-1.5 text-xs font-normal text-violet-400">({t("dash.you")})</span>}</b><b className="flex shrink-0 items-center gap-1 tabular-nums"><ArrowUp size={14} strokeWidth={3} className="text-orange-400" aria-hidden />{formatSpeed(p.upload_bytes_per_sec)}</b></div>
        <div className="my-1 h-1.5 overflow-hidden rounded-full bg-field"><div className="h-full rounded-full bg-violet-500 transition-[width] duration-700" style={{ width: `${percent ?? 0}%` }} /></div>
        <div className="flex justify-between gap-2 text-xs text-muted"><span className="truncate">{what}</span><span className="shrink-0 tabular-nums">{percent !== null && `${percent} %`}</span></div>
      </div>
    </li>
  );
}
