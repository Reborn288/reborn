// What «La red Reborn» shows of the coordinator's figures.
import { useEffect, useState } from "react";
import { ipc, type CommunityOverview } from "./ipc";

export type Rank = CommunityOverview["ranking"][number];
export type Person = CommunityOverview["online"][number];

/** Who is really uploading, fastest first (connected but idle people are left out). */
export function uploadingNow(online: Person[]): Person[] {
  return online.filter((p) => p.upload_bytes_per_sec > 0).sort((a, b) => b.upload_bytes_per_sec - a.upload_bytes_per_sec);
}

/**
 * `size` rows of the ranking with yours in the middle, or as close to it as
 * the ends allow. Older coordinators send the first 50 and your own row, so
 * further down the rows above yours are the last ones they sent. Without a row
 * of your own, the places right after the podium.
 */
export function aroundYou(ranking: Rank[], size: number): Rank[] {
  const sorted = [...ranking].sort((a, b) => a.position - b.position);
  const me = sorted.findIndex((r) => r.you);
  const wanted = me < 0 ? 3 : me - Math.floor(size / 2);
  const start = Math.max(0, Math.min(wanted, sorted.length - size));
  return me < 0 ? sorted.slice(3, 3 + size) : sorted.slice(start, start + size);
}

/** The network's figures, refreshed every 15 s; undefined until they arrive. */
export function useCommunity(): CommunityOverview | null | undefined {
  const [c, setC] = useState<CommunityOverview | null>();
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
  return c;
}
