/**
 * Now playing pulls down to close from anywhere on it, not only from the
 * cover: the title, the buttons, the empty space. While the screen is
 * scrolled to its top, a press that heads down moves the whole screen with
 * the finger; past the distance (or with a flick) it closes, short of it
 * it springs back. A press that heads up scrolls the cards as before, the
 * seek line and the cover keep their own drags, and a pull never also taps
 * the button it started on.
 */
import { useEffect, useRef, type RefObject } from "react";
import { CLOSE_FRACTION, FLICK_MIN_PX, FLICK_SPEED, FLICK_WINDOW_MS } from "./gestures";
import { reduced, release, run } from "./motion";

/** Where a press is left alone: what has its own drag. */
export const OWN_DRAG = ".ph-np__art, .ph-seek, [role=slider], input, textarea, .ph-handle, [data-no-pull]";
/** The finger moves this far before the pull decides it is one (past a tap's wobble, so a tap still lands). */
export const PULL_LOCK_PX = 12;
/** A short pull springs back in this long. */
const SNAP_MS = 220;

/** Whether a pull this far down, this fast (px per ms), closes a screen this tall. */
export function pullCloses(dy: number, vy: number, height: number): boolean {
  return dy >= height * CLOSE_FRACTION || (vy >= FLICK_SPEED && dy >= FLICK_MIN_PX);
}

/**
 * Whether a press that has moved (dx, dy) from where it went down, on a box
 * scrolled to `top`, is a pull: down, more than sideways, from the top.
 * `null` while it hasn't moved far enough to tell.
 */
export function pullClaims(dx: number, dy: number, top: number): boolean | null {
  if (Math.hypot(dx, dy) < PULL_LOCK_PX) return null;
  return top <= 0 && dy > 0 && dy > Math.abs(dx) * 1.2;
}

export function usePullToClose(screen: RefObject<HTMLElement | null>, scroller: RefObject<HTMLElement | null>, close: () => void) {
  const closeRef = useRef(close);
  closeRef.current = close;
  useEffect(() => {
    const box = scroller.current;
    if (!box) return;
    let g: { id: number; x0: number; y0: number; top: number; claimed: boolean | null; dy: number; vy: number; lastY: number; lastT: number } | null = null;
    const now = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
    const down = (e: PointerEvent) => {
      // A new first finger takes over from a press that never ended.
      if ((g && !e.isPrimary) || (e.pointerType === "mouse" && e.button !== 0)) return;
      g = null;
      if (e.target instanceof Element && e.target.closest(OWN_DRAG)) return;
      g = { id: e.pointerId, x0: e.clientX, y0: e.clientY, top: box.scrollTop, claimed: null, dy: 0, vy: 0, lastY: e.clientY, lastT: now() };
    };
    const move = (e: PointerEvent) => {
      if (!g || e.pointerId !== g.id) return;
      const dx = e.clientX - g.x0;
      const dy = e.clientY - g.y0;
      if (g.claimed === null) {
        const c = pullClaims(dx, dy, Math.min(g.top, box.scrollTop));
        if (c === null) return;
        if (!c) {
          g = null;
          return;
        }
        g.claimed = true;
        box.setPointerCapture?.(e.pointerId);
      }
      const t = now();
      g.vy = (e.clientY - g.lastY) / Math.max(1, t - g.lastT);
      g.lastY = e.clientY;
      g.lastT = t;
      g.dy = Math.max(0, dy);
      const sec = screen.current;
      if (sec && !reduced()) {
        sec.classList.add("is-dragging");
        sec.style.transform = `translateY(${g.dy}px)`;
      }
    };
    const end = (e: PointerEvent, cancelled: boolean) => {
      if (!g || e.pointerId !== g.id) return;
      const s = g;
      g = null;
      if (!s.claimed) return;
      const sec = screen.current;
      const vy = now() - s.lastT > FLICK_WINDOW_MS ? 0 : s.vy;
      if (!cancelled && pullCloses(s.dy, vy, sec?.clientHeight || window.innerHeight)) {
        // The close carries on from where the finger left the screen.
        sec?.classList.remove("is-dragging");
        closeRef.current();
        return;
      }
      if (!sec) return;
      const from = sec.style.transform;
      sec.classList.remove("is-dragging");
      sec.style.transform = "";
      if (from && !reduced()) void run(sec, [{ transform: from }, { transform: "none" }], SNAP_MS).done.then(() => release(sec));
    };
    // Once it is a pull, the cards under the finger mustn't scroll (the browser would take the press away).
    const touchMove = (e: TouchEvent) => {
      if (!g || !e.cancelable) return;
      const t = e.touches[0];
      if (!t) return;
      const dx = t.clientX - g.x0;
      const dy = t.clientY - g.y0;
      if (g.claimed || (g.claimed === null && Math.min(g.top, box.scrollTop) <= 0 && dy > 0 && dy > Math.abs(dx) * 1.2)) e.preventDefault();
    };
    const up = (e: PointerEvent) => end(e, false);
    const cancel = (e: PointerEvent) => end(e, true);
    box.addEventListener("pointerdown", down);
    box.addEventListener("pointermove", move);
    box.addEventListener("pointerup", up);
    box.addEventListener("pointercancel", cancel);
    box.addEventListener("touchmove", touchMove, { passive: false });
    return () => {
      box.removeEventListener("pointerdown", down);
      box.removeEventListener("pointermove", move);
      box.removeEventListener("pointerup", up);
      box.removeEventListener("pointercancel", cancel);
      box.removeEventListener("touchmove", touchMove);
    };
  }, [screen, scroller]);
}
