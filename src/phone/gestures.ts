/**
 * The artwork's two gestures on the phone's now playing screen: a sideways
 * swipe skips (left for the next song, right for the previous one) and a
 * pull down closes the player. The art follows the finger; letting go short
 * of the distance, without a flick, snaps it back. Nothing else (no swipe up).
 * The hook only reports; NowPlaying's cover deck moves things.
 */
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { tap } from "./bits";

/** A swipe past this share of the width skips. */
export const SKIP_FRACTION = 0.3;
/** A pull past this share of the height closes. */
export const CLOSE_FRACTION = 0.25;
/** A flick at this speed (px per ms) counts however short it was. */
export const FLICK_SPEED = 0.6;
/** A flick still has to travel this far, so a tap never skips. */
export const FLICK_MIN_PX = 24;
/** A finger that held still this long before lifting has no speed left: no flick. */
export const FLICK_WINDOW_MS = 100;
/** The finger has to move this far before the gesture picks a direction. */
export const AXIS_LOCK_PX = 10;
/** Pulling up gives this much (rubber band), then stops. */
export const UP_GIVE_PX = 24;

export type Axis = "x" | "y";
export type Outcome = "next" | "previous" | "close" | "snap";

/** Which way the gesture goes, once the finger has moved far enough. */
export function lockAxis(dx: number, dy: number): Axis | null {
  if (Math.hypot(dx, dy) < AXIS_LOCK_PX) return null;
  return Math.abs(dx) > Math.abs(dy) ? "x" : "y";
}

/** What letting go does. Velocities are px per ms, positive right and down. */
export function release(g: { axis: Axis | null; dx: number; dy: number; vx: number; vy: number; width: number; height: number }): Outcome {
  if (g.axis === "x") {
    const far = Math.abs(g.dx) >= g.width * SKIP_FRACTION;
    const flick = Math.abs(g.vx) >= FLICK_SPEED && Math.abs(g.dx) >= FLICK_MIN_PX && Math.sign(g.vx) === Math.sign(g.dx);
    if (far || flick) return g.dx < 0 ? "next" : "previous";
    return "snap";
  }
  if (g.axis === "y" && g.dy > 0) {
    const far = g.dy >= g.height * CLOSE_FRACTION;
    const flick = g.vy >= FLICK_SPEED && g.dy >= FLICK_MIN_PX;
    if (far || flick) return "close";
  }
  return "snap";
}

/** Where the art sits while the finger is down: along the locked axis only. */
export function follow(axis: Axis | null, dx: number, dy: number): { x: number; y: number } {
  if (axis === "x") return { x: dx, y: 0 };
  if (axis === "y") return { x: 0, y: dy >= 0 ? dy : Math.max(-UP_GIVE_PX, dy / 3) };
  return { x: 0, y: 0 };
}

interface Track {
  id: number;
  x0: number;
  y0: number;
  axis: Axis | null;
  last: { x: number; y: number; t: number };
  v: { x: number; y: number };
}

/** Where a drag of the art ended up when the finger lifted, and how fast it was going. */
export interface ArtRelease {
  axis: Axis | null;
  dx: number;
  dy: number;
  vx: number;
  vy: number;
  /** Where the art or the screen sat when the finger lifted (follow()). */
  at: { x: number; y: number };
  /** The press was taken away (by the system), not lifted. */
  cancelled?: boolean;
}

/**
 * Pointer handlers for the artwork. Nothing here renders: every move goes
 * straight to `place` (which writes a transform), and letting go hands the
 * outcome to `done`, so a drag never redraws the screen. `size` gives the
 * width (for skips) and the screen height (for the pull). The handlers keep
 * their identity across renders.
 */
export function useArtGestures(opts: {
  size: () => { width: number; height: number };
  /** The finger moved: put the art (x) or the screen (y) here. */
  place: (at: { x: number; y: number }, axis: Axis) => void;
  /** The finger lifted or was cancelled (a cancel is always "snap"). */
  done: (outcome: Outcome, g: ArtRelease) => void;
  /** A press began (so a settle still running can finish first). */
  start?: () => void;
}) {
  const t = useRef<Track | null>(null);
  const o = useRef(opts);
  o.current = opts;
  const [handlers] = useState(() => {
    const now = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
    const onPointerDown = (e: ReactPointerEvent<HTMLElement>) => {
      if (e.button !== 0 && e.pointerType === "mouse") return;
      o.current.start?.();
      t.current = { id: e.pointerId, x0: e.clientX, y0: e.clientY, axis: null, last: { x: e.clientX, y: e.clientY, t: now() }, v: { x: 0, y: 0 } };
      e.currentTarget.setPointerCapture?.(e.pointerId);
    };
    const onPointerMove = (e: ReactPointerEvent<HTMLElement>) => {
      const g = t.current;
      if (!g || g.id !== e.pointerId) return;
      const dx = e.clientX - g.x0;
      const dy = e.clientY - g.y0;
      g.axis ??= lockAxis(dx, dy);
      const at = now();
      const dt = Math.max(1, at - g.last.t);
      g.v = { x: (e.clientX - g.last.x) / dt, y: (e.clientY - g.last.y) / dt };
      g.last = { x: e.clientX, y: e.clientY, t: at };
      if (g.axis) o.current.place(follow(g.axis, dx, dy), g.axis);
    };
    const end = (e: ReactPointerEvent<HTMLElement>, cancelled: boolean) => {
      const g = t.current;
      if (!g || g.id !== e.pointerId) return;
      t.current = null;
      const { width, height } = o.current.size();
      const dx = e.clientX - g.x0;
      const dy = e.clientY - g.y0;
      // The speed of the last move, unless the finger stopped after it.
      const v = now() - g.last.t > FLICK_WINDOW_MS ? { x: 0, y: 0 } : g.v;
      const outcome = cancelled ? "snap" : release({ axis: g.axis, dx, dy, vx: v.x, vy: v.y, width, height });
      o.current.done(outcome, { axis: g.axis, dx, dy, vx: v.x, vy: v.y, at: follow(g.axis, dx, dy), cancelled });
    };
    return {
      onPointerDown,
      onPointerMove,
      onPointerUp: (e: ReactPointerEvent<HTMLElement>) => end(e, false),
      onPointerCancel: (e: ReactPointerEvent<HTMLElement>) => end(e, true),
    };
  });
  return handlers;
}

/**
 * A press that moves farther than this is a swipe or a scroll, never a tap.
 * A still press can last as long as it likes. (8 was tight enough that an
 * ordinary thumb tap sometimes failed it and needed a second try.)
 */
export const TAP_SLOP_PX = 10;

/** A tap shorter than this still shows its press for this long. */
export const PRESS_MIN_MS = 90;

/** The class a control wears while a finger is on it. */
export const PRESSED = "is-pressed";

/** What answers a press: buttons, links and anything acting as one. Sliders and drag handles don't. */
const PRESSABLE = 'button, a[href], [role="button"], [role="tab"], [role="switch"], [role="radio"], [role="checkbox"], [role="option"], [role="menuitem"]';

/** The control a press at `target` lights, if any. */
export function pressTarget(target: EventTarget | null, root: HTMLElement): HTMLElement | null {
  if (!(target instanceof Element)) return null;
  const el = target.closest<HTMLElement>(PRESSABLE);
  if (!el || !root.contains(el)) return null;
  if (el.matches(':disabled, [aria-disabled="true"], .ph-handle, [data-no-press]')) return null;
  return el;
}

/**
 * Keeps swipes from acting as taps anywhere under `root`: a press that
 * moved more than TAP_SLOP_PX, or during which anything scrolled, doesn't
 * click what it started on. The control under the finger wears PRESSED
 * from the moment it goes down until it lifts, and loses it as soon as the
 * press turns into a swipe or a scroll. Returns a function that removes it.
 */
export function installTapGuard(root: HTMLElement): () => void {
  let start: { x: number; y: number; id: number; target: Node | null; scrolls: Map<Element, [number, number]> } | null = null;
  let moved = false;
  let lit: HTMLElement | null = null;
  let litAt = 0;
  const now = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
  const unlight = () => {
    lit?.classList.remove(PRESSED);
    lit = null;
  };
  const down = (e: PointerEvent) => {
    // Where every box around the press was scrolled, so only a real scroll (not the
    // last tick of one that is settling) turns the press into a scroll.
    const scrolls = new Map<Element, [number, number]>();
    for (let el = e.target instanceof Element ? e.target : null; el; el = el.parentElement) scrolls.set(el, [el.scrollTop, el.scrollLeft]);
    const doc = document.scrollingElement;
    if (doc) scrolls.set(doc, [doc.scrollTop, doc.scrollLeft]);
    start = { x: e.clientX, y: e.clientY, id: e.pointerId, target: e.target instanceof Node ? e.target : null, scrolls };
    moved = false;
    unlight();
    if (e.pointerType === "mouse" && e.button !== 0) return;
    lit = pressTarget(e.target, root);
    litAt = now();
    lit?.classList.add(PRESSED);
  };
  const move = (e: PointerEvent) => {
    if (!start || e.pointerId !== start.id || moved) return;
    if (Math.hypot(e.clientX - start.x, e.clientY - start.y) > TAP_SLOP_PX) {
      moved = true;
      unlight();
    }
  };
  // Only a scroll of something the press is inside counts: a page still
  // settling elsewhere (or the one under a sheet) mustn't eat a tab's tap.
  const scrolled = (e: Event) => {
    const box = e.target === document ? (document.scrollingElement ?? document.documentElement) : e.target;
    if (!start || !(box instanceof Element) || !start.target || !box.contains(start.target)) return;
    const was = start.scrolls.get(box);
    const far = was ? Math.abs(box.scrollTop - was[0]) + Math.abs(box.scrollLeft - was[1]) : Infinity;
    if (far > TAP_SLOP_PX) {
      moved = true;
      unlight();
    }

  };
  const click = (e: MouseEvent) => {
    if (!moved) return;
    moved = false;
    e.preventDefault();
    e.stopPropagation();
  };
  // A quick tap still shows: the light stays at least PRESS_MIN_MS.
  const up = (e: PointerEvent) => {
    if (start && e.pointerId !== start.id) return;
    start = null;
    const el = lit;
    if (!el) return;
    lit = null;
    const held = now() - litAt;
    if (e.type === "pointercancel" || held >= PRESS_MIN_MS) el.classList.remove(PRESSED);
    else setTimeout(() => el !== lit && el.classList.remove(PRESSED), PRESS_MIN_MS - held);
  };
  root.addEventListener("pointerdown", down, true);
  root.addEventListener("pointermove", move, true);
  root.addEventListener("pointerup", up, true);
  root.addEventListener("pointercancel", up, true);
  root.addEventListener("scroll", scrolled, true);
  root.addEventListener("click", click, true);
  return () => {
    unlight();
    root.removeEventListener("pointerdown", down, true);
    root.removeEventListener("pointermove", move, true);
    root.removeEventListener("pointerup", up, true);
    root.removeEventListener("pointercancel", up, true);
    root.removeEventListener("scroll", scrolled, true);
    root.removeEventListener("click", click, true);
  };
}

/** A drag this far up or down the page puts the keyboard away. */
export const KEYBOARD_DRAG_PX = 12;

/**
 * Puts the keyboard away once the finger drags the page, the way a phone's
 * own lists do, so the results under it can be read. Taps in the field,
 * and sideways drags (the filter chips), leave it up.
 */
export function useKeyboardAwayOnDrag(on: boolean, field: { current: HTMLInputElement | null }) {
  useEffect(() => {
    if (!on) return;
    let start: { x: number; y: number } | null = null;
    const down = (e: TouchEvent) => {
      const t = e.touches[0];
      start = t && e.target !== field.current ? { x: t.clientX, y: t.clientY } : null;
    };
    const move = (e: TouchEvent) => {
      const t = e.touches[0];
      if (!start || !t) return;
      const dy = Math.abs(t.clientY - start.y);
      if (dy >= KEYBOARD_DRAG_PX && dy > Math.abs(t.clientX - start.x)) {
        start = null;
        field.current?.blur();
      }
    };
    document.addEventListener("touchstart", down, { passive: true, capture: true });
    document.addEventListener("touchmove", move, { passive: true, capture: true });
    return () => {
      document.removeEventListener("touchstart", down, { capture: true });
      document.removeEventListener("touchmove", move, { capture: true });
    };
  }, [on, field]);
}

/** A still press this long opens the menu of what it is on (a song, a record, a playlist). */
export const HOLD_MS = 450;

/** What a long press on an element does, for elements without a More button to stand for. */
const holds = new WeakMap<Element, () => void>();

/**
 * A ref that makes an element answer a long press with `run` (opening its
 * sheet, usually). Rows with a More button can instead wear `data-hold`,
 * with `data-hold-menu` on the button: a long press then presses it.
 */
export function holdRef(run: (() => void) | undefined): (el: HTMLElement | null) => void {
  return (el) => {
    if (!el) return;
    if (run) holds.set(el, run);
    else holds.delete(el);
  };
}

/** Sent on the document when a long press opens a menu: swipes under the finger let go. */
export const HELD_EVENT = "platter-held";

/** What a long press at `target` would do inside `root`, if anything. */
export function holdAction(target: EventTarget | null, root: HTMLElement): (() => void) | null {
  for (let el = target instanceof Element ? target : null; el && el !== root; el = el.parentElement) {
    if (el.matches('.ph-handle, input, textarea, [role="slider"], [data-no-hold]')) return null;
    const run = holds.get(el);
    if (run) return run;
    if (el.hasAttribute("data-hold")) {
      const menu = el.querySelector<HTMLElement>("[data-hold-menu]");
      return menu && !menu.matches(":disabled") ? () => menu.click() : null;
    }
  }
  return null;
}

/**
 * Long press anywhere under `root`: a press that stays within TAP_SLOP_PX,
 * with nothing scrolling, for HOLD_MS opens the menu of the row or tile
 * under it (with a firm tick), and the tap that would follow on lifting
 * is swallowed, so a held song never also plays. The system's own long
 * press (text callouts, the browser's menu) is kept out of the way.
 * Returns a function that removes it.
 */
export function installLongPress(root: HTMLElement): () => void {
  let press: { id: number; x: number; y: number; target: Node | null; timer: ReturnType<typeof setTimeout> } | null = null;
  let held = false;
  const cancel = () => {
    if (press) clearTimeout(press.timer);
    press = null;
  };
  // A new press anywhere means the held one's click isn't coming (WebKit often sends none after a hold).
  const anyDown = () => {
    held = false;
  };
  const down = (e: PointerEvent) => {
    cancel();
    if (e.pointerType === "mouse" && e.button !== 0) return;
    const run = holdAction(e.target, root);
    if (!run) return;
    const at = { id: e.pointerId, x: e.clientX, y: e.clientY, target: e.target instanceof Node ? e.target : null };
    press = {
      ...at,
      timer: setTimeout(() => {
        const was = press;
        press = null;
        // What it landed on went away mid-press (a cover that finished
        // loading): its lift went there too, so whether it's still held
        // can't be told. Better no menu than one after a plain tap.
        if (was?.target && !was.target.isConnected) return;
        // The press light goes out: the row isn't being tapped.
        root.querySelectorAll(`.${PRESSED}`).forEach((el) => el.classList.remove(PRESSED));
        tap("medium", true);
        run();
        document.dispatchEvent(new Event(HELD_EVENT));
        // Only now: the More button's own click (run) has to get through.
        held = true;
      }, HOLD_MS),
    };
  };
  const move = (e: PointerEvent) => {
    if (press && e.pointerId === press.id && Math.hypot(e.clientX - press.x, e.clientY - press.y) > TAP_SLOP_PX) cancel();
  };
  const up = (e: PointerEvent) => {
    if (press && e.pointerId === press.id) cancel();
  };
  // A held press's click lands after the sheet opened: it mustn't play the row.
  // (Watched on the document: the click can land on the sheet that just opened over the row.)
  const click = (e: MouseEvent) => {
    if (!held) return;
    held = false;
    e.preventDefault();
    e.stopPropagation();
  };
  const menu = (e: Event) => {
    if (press || held || holdAction(e.target, root)) e.preventDefault();
  };
  // Only a scroll of something the press is in counts (a lyric line or a marquee moving elsewhere doesn't).
  const scrolled = (e: Event) => {
    const box = e.target === document ? document.scrollingElement : e.target;
    if (press && box instanceof Element && press.target && box.contains(press.target)) cancel();
  };
  document.addEventListener("pointerdown", anyDown, true);
  root.addEventListener("pointerdown", down, true);
  root.addEventListener("pointermove", move, true);
  root.addEventListener("pointerup", up, true);
  root.addEventListener("pointercancel", cancel, true);
  root.addEventListener("scroll", scrolled, true);
  document.addEventListener("click", click, true);
  root.addEventListener("contextmenu", menu, true);
  return () => {
    cancel();
    document.removeEventListener("pointerdown", anyDown, true);
    root.removeEventListener("pointerdown", down, true);
    root.removeEventListener("pointermove", move, true);
    root.removeEventListener("pointerup", up, true);
    root.removeEventListener("pointercancel", cancel, true);
    root.removeEventListener("scroll", scrolled, true);
    document.removeEventListener("click", click, true);
    root.removeEventListener("contextmenu", menu, true);
  };
}
