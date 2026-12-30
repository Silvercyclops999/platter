/**
 * The mini player's swipes: sideways over it changes the song (left for the
 * next one, right for the one before), and up opens now playing. The song
 * and its cover follow a sideways finger and slide off when it goes past
 * the distance (or flicks); short of it they spring back. An upward pull
 * lifts the whole player a little before it opens. A press that goes up or
 * down first never skips, and a tap still opens the player.
 */
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { FLICK_MIN_PX, FLICK_SPEED, FLICK_WINDOW_MS, lockAxis, type Axis } from "./gestures";
import { EASE, reduced, run } from "./motion";

/** A sideways swipe past this share of the mini player's width changes the song. */
export const MINI_SKIP_FRACTION = 0.25;
/** An upward swipe this far opens now playing. */
export const MINI_OPEN_PX = 36;
/** How far up the player follows the finger, at a third of its pace. */
export const MINI_LIFT_MAX_PX = 16;

export type MiniOutcome = "next" | "previous" | "open" | "snap";

/** What letting go does. Velocities in px per ms, positive right and down. */
export function miniRelease(g: { axis: Axis | null; dx: number; dy: number; vx: number; vy: number; width: number }): MiniOutcome {
  if (g.axis === "x") {
    const far = Math.abs(g.dx) >= g.width * MINI_SKIP_FRACTION;
    const flick = Math.abs(g.vx) >= FLICK_SPEED && Math.abs(g.dx) >= FLICK_MIN_PX && Math.sign(g.vx) === Math.sign(g.dx);
    if (far || flick) return g.dx < 0 ? "next" : "previous";
  }
  if (g.axis === "y" && g.dy < 0) {
    if (-g.dy >= MINI_OPEN_PX || (-g.vy >= FLICK_SPEED && -g.dy >= FLICK_MIN_PX)) return "open";
  }
  return "snap";
}

interface Press {
  id: number;
  x0: number;
  y0: number;
  axis: Axis | null;
  dx: number;
  dy: number;
  last: { x: number; y: number; t: number };
  v: { x: number; y: number };
}

/**
 * Handlers for the mini player's box. `song` is the part that slides (the
 * cover and the words), `songKey` names what plays, so the next song can
 * slide in once it is there.
 */
export function useMiniSwipe(opts: {
  box: () => HTMLElement | null;
  song: () => HTMLElement | null;
  songKey: string;
  next: () => unknown;
  previous: () => unknown;
  open: () => void;
}) {
  const o = useRef(opts);
  o.current = opts;
  const p = useRef<Press | null>(null);
  const back = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(back.current), []);
  // The side the next song comes in from, once the player answers.
  const [incoming, setIncoming] = useState<1 | -1 | 0>(0);

  useEffect(() => {
    if (!incoming) return;
    const el = o.current.song();
    const done = () => {
      if (el) {
        el.getAnimations?.().forEach((a) => a.cancel());
        el.style.transform = "";
        el.style.opacity = "";
      }
      setIncoming(0);
    };
    // The new song slides in from the side it was pushed toward.
    if (!el || reduced()) return done();
    const a = run(el, [{ transform: `translateX(${incoming * 48}px)`, opacity: 0 }, { transform: "none", opacity: 1 }], 220, { easing: EASE });
    void a.done.then(done);
    return () => a.cancel();
  }, [opts.songKey]); // eslint-disable-line react-hooks/exhaustive-deps

  const now = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
  const place = (g: Press) => {
    const song = o.current.song();
    const box = o.current.box();
    if (reduced()) return;
    if (g.axis === "x" && song) {
      song.style.transform = `translateX(${g.dx}px)`;
      song.style.opacity = String(Math.max(0.35, 1 - Math.abs(g.dx) / ((box?.clientWidth || 360) * 0.9)));
    }
    if (g.axis === "y" && box) box.style.translate = `0 ${Math.max(-MINI_LIFT_MAX_PX, Math.min(0, g.dy / 3))}px`;
  };
  const settle = (g: Press, outcome: MiniOutcome) => {
    const song = o.current.song();
    const box = o.current.box();
    if (box?.style.translate) {
      const from = box.style.translate;
      box.style.translate = "";
      if (!reduced()) run(box, [{ translate: from }, { translate: "0 0" }], 180);
    }
    if (outcome === "next" || outcome === "previous") {
      const dir = outcome === "next" ? -1 : 1;
      // Off it goes; the next song comes in from the other side when it plays.
      if (song && !reduced()) {
        const w = box?.clientWidth || 360;
        const a = run(song, [{ transform: `translateX(${g.dx}px)`, opacity: song.style.opacity || 1 }, { transform: `translateX(${dir * w * 0.6}px)`, opacity: 0 }], 160);
        song.style.transform = `translateX(${dir * w * 0.6}px)`;
        song.style.opacity = "0";
        void a.done.then(() => a.cancel());
        setIncoming(dir === -1 ? 1 : -1);
      }
      const key = o.current.songKey;
      // The same song again (back to its start, or nothing after the last one): it comes back in.
      const comeBack = () => {
        clearTimeout(back.current);
        if (!song || o.current.songKey !== key || song.style.opacity !== "0") return;
        song.style.transform = "";
        song.style.opacity = "";
        setIncoming(0);
        if (!reduced()) run(song, [{ transform: `translateX(${-dir * 48}px)`, opacity: 0 }, { transform: "none", opacity: 1 }], 220, { easing: EASE });
      };
      clearTimeout(back.current);
      back.current = setTimeout(comeBack, 1500);
      void Promise.resolve(outcome === "next" ? o.current.next() : o.current.previous())
        .catch(() => undefined)
        .then(() => {
          clearTimeout(back.current);
          // A moment for the new song's state to arrive before deciding it didn't change.
          back.current = setTimeout(comeBack, 250);
        });
      return;
    }
    if (song && song.style.transform) {
      const from = song.style.transform;
      song.style.transform = "";
      song.style.opacity = "";
      if (!reduced()) run(song, [{ transform: from }, { transform: "none" }], 200);
    }
    if (outcome === "open") o.current.open();
  };

  return {
    onPointerDown: (e: ReactPointerEvent<HTMLElement>) => {
      // A new first finger takes over from a press that never ended (its node went away mid-press).
      if ((p.current && !e.isPrimary) || (e.pointerType === "mouse" && e.button !== 0)) return;
      p.current = { id: e.pointerId, x0: e.clientX, y0: e.clientY, axis: null, dx: 0, dy: 0, last: { x: e.clientX, y: e.clientY, t: now() }, v: { x: 0, y: 0 } };
    },
    onPointerMove: (e: ReactPointerEvent<HTMLElement>) => {
      const g = p.current;
      if (!g || g.id !== e.pointerId) return;
      g.dx = e.clientX - g.x0;
      g.dy = e.clientY - g.y0;
      if (!g.axis) {
        const axis = lockAxis(g.dx, g.dy);
        if (!axis) return;
        // Downward does nothing here.
        if (axis === "y" && g.dy > 0) {
          p.current = null;
          return;
        }
        g.axis = axis;
        e.currentTarget.setPointerCapture?.(e.pointerId);
      }
      const t = now();
      const dt = Math.max(1, t - g.last.t);
      g.v = { x: (e.clientX - g.last.x) / dt, y: (e.clientY - g.last.y) / dt };
      g.last = { x: e.clientX, y: e.clientY, t };
      place(g);
    },
    onPointerUp: (e: ReactPointerEvent<HTMLElement>) => {
      const g = p.current;
      if (!g || g.id !== e.pointerId) return;
      p.current = null;
      if (!g.axis) return;
      const v = now() - g.last.t > FLICK_WINDOW_MS ? { x: 0, y: 0 } : g.v;
      const width = o.current.box()?.clientWidth || 360;
      settle(g, miniRelease({ axis: g.axis, dx: g.dx, dy: g.dy, vx: v.x, vy: v.y, width }));
    },
    onPointerCancel: (e: ReactPointerEvent<HTMLElement>) => {
      const g = p.current;
      if (!g || g.id !== e.pointerId) return;
      p.current = null;
      if (g.axis) settle(g, "snap");
    },
  };
}
