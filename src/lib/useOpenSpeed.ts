/**
 * Times how long a page takes to show what it opened for (an album's
 * songs), from the tap that opened it, and keeps it for Settings > Speed on
 * this device. Once per page and id.
 */
import { useEffect, useRef } from "react";
import { backend } from "./backend";
import { lastNavAt } from "../stores/router";
import type { SpeedKind } from "./types";

/** A tap longer ago than this didn't open the page (a restored window did). */
const NAV_WINDOW_MS = 5_000;

export function openStart(now: number, nav: number): number {
  return now - nav >= 0 && now - nav < NAV_WINDOW_MS ? nav : now;
}

export function useOpenSpeed(kind: SpeedKind, id: string, ready: boolean): void {
  const timer = useRef<{ id: string; start: number; done: boolean } | null>(null);
  if (timer.current?.id !== id) {
    const now = performance.now();
    timer.current = { id, start: openStart(now, lastNavAt()), done: false };
  }
  useEffect(() => {
    const t = timer.current;
    if (!ready || !t || t.done) return;
    // After the songs are painted, not just rendered.
    const raf = requestAnimationFrame(() => {
      if (t.done) return;
      t.done = true;
      const ms = Math.round(performance.now() - t.start);
      backend.speedMark(kind, ms).catch(() => {});
    });
    return () => cancelAnimationFrame(raf);
  }, [kind, ready, id]);
}
