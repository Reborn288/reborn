// How speeds are shown everywhere: bits (Mbps, as connections are sold) by
// default, or bytes (MB/s). Amounts of data (GB, TB) are always in bytes.
import { useSyncExternalStore } from "react";

export type SpeedUnit = "bits" | "bytes";
export const SPEED_LABEL: Record<SpeedUnit, string> = { bits: "Mbps", bytes: "MB/s" };

const KEY = "reborn-speed-unit";
const listeners = new Set<() => void>();
let current: SpeedUnit = localStorage.getItem(KEY) === "bytes" ? "bytes" : "bits";

export const speedUnit = (): SpeedUnit => current;

export function setSpeedUnit(next: SpeedUnit) {
  current = next;
  localStorage.setItem(KEY, next);
  listeners.forEach((l) => l());
}

/** Re-renders the component when the unit changes. */
export function useSpeedUnit(): SpeedUnit {
  return useSyncExternalStore((l) => {
    listeners.add(l);
    return () => listeners.delete(l);
  }, speedUnit);
}
