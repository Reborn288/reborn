// How long the upload in progress still needs, from how it really advances.
import { useEffect, useRef, useState } from "react";

/** The pace is the average of this long: steady, but it follows a change. */
const WINDOW = 60;
/** Before this there is too little to tell. */
const ENOUGH = 8;

export interface Sample { t: number; done: number }

/** Adds a sample, forgetting the ones out of the window. Going backwards
 * means another transfer: it starts again. */
export function addSample(samples: Sample[], next: Sample): Sample[] {
  const last = samples[samples.length - 1];
  if (last && next.done < last.done) return [next];
  return [...samples.filter((s) => next.t - s.t <= WINDOW), next];
}

/** Seconds left, or null while it cannot be told. */
export function secondsLeft(samples: Sample[], total: number): number | null {
  const first = samples[0];
  const last = samples[samples.length - 1];
  if (!first || !last || last.t - first.t < ENOUGH || last.done <= first.done) return null;
  return Math.max(0, total - last.done) / ((last.done - first.done) / (last.t - first.t));
}

/** `key` tells one upload from the next; null = nothing in progress. */
export function useSecondsLeft(key: string | null, done: number, total: number, tick: unknown): number | null {
  const state = useRef<{ key: string | null; samples: Sample[] }>({ key: null, samples: [] });
  const [left, setLeft] = useState<number | null>(null);
  useEffect(() => {
    if (state.current.key !== key) state.current = { key, samples: [] };
    if (key === null) return setLeft(null);
    state.current.samples = addSample(state.current.samples, { t: performance.now() / 1000, done });
    setLeft(secondsLeft(state.current.samples, total));
  }, [key, done, total, tick]);
  return left;
}
