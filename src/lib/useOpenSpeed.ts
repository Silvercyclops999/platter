/**
 * Times how long a page takes to show what it opened for (an album's
 * songs), from the tap that opened it, and keeps it for Settings > Speed on
 * this device. Once per page and id. Home says when it first shows, for how
 * long the app takes to open.
 */
import { useEffect, useRef } from "react";
import { backend } from "./backend";
import { usePhoneForm } from "../phone/form";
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

let homeShown = false;
/** The page was out of sight while the app was opening, or signing in came first: nobody was waiting for Home. */
let wasHidden = false;
/** Out of sight from the very start: on a phone, started by the car or in the background. A computer's window always starts hidden, so it says nothing there. */
let hiddenAtStart = false;
if (typeof document !== "undefined") {
  hiddenAtStart = document.visibilityState === "hidden";
  const look = () => {
    if (document.visibilityState === "hidden") wasHidden = true;
    if (homeShown || wasHidden) document.removeEventListener("visibilitychange", look);
  };
  document.addEventListener("visibilitychange", look);
}

/** This start isn't one to time (a sign-in stands before Home). */
export function skipAppOpenSpeed(): void {
  wasHidden = true;
}

/** Home has its content: the app has opened. Only the first time counts. */
export function useAppOpenSpeed(ready: boolean): void {
  useEffect(() => {
    if (!ready || homeShown) return;
    const raf = requestAnimationFrame(() => {
      if (homeShown) return;
      homeShown = true;
      if (!wasHidden && !(hiddenAtStart && usePhoneForm.getState().phone)) backend.speedMark("appOpen", Math.round(performance.now())).catch(() => {});
    });
    return () => cancelAnimationFrame(raf);
  }, [ready]);
}

/** Tests: the app is opening again. */
export function resetAppOpenForTests(hidden = false): void {
  homeShown = false;
  wasHidden = hidden;
}
