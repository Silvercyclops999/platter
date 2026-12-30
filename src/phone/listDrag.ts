/**
 * Dragging a row up or down a list by its handle (the queue, a playlist in
 * Edit). The row follows the finger, the rows it passes slide out of its
 * way, a light tick marks each new place, and letting go hands the place to
 * `drop`. Held near the top or bottom of the scrolling box, the list scrolls
 * by itself so a row can travel further than the screen. Nothing changes in
 * the list until the finger lifts.
 */
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { tap } from "./bits";

/** Held this close to the top or bottom of the box, the list scrolls. */
export const AUTO_SCROLL_EDGE_PX = 56;
/** The fastest it scrolls, in px per frame, with the finger right at the edge. */
export const AUTO_SCROLL_MAX_PX = 14;

export interface ListDrag {
  /** The dragged row's place. */
  from: number;
  /** Where it would land, counted in the list without it. */
  to: number;
  /** How far the row has moved down the list (scrolling included), px. */
  moved: number;
}

/** Where a row of a list of even rows lands after moving `moved` px. */
export function evenTarget(from: number, moved: number, count: number, rowPx: number): number {
  return Math.max(0, Math.min(count - 1, from + Math.round(moved / rowPx)));
}

/** Where a row lands among rows whose middles sit at `mids` (list order, the dragged one included). */
export function midsTarget(from: number, mid: number, mids: number[]): number {
  let n = 0;
  for (let i = 0; i < mids.length; i++) if (i !== from && mids[i] < mid) n++;
  return n;
}

/** How far row `i` sits out of its place while `d` is dragged: the dragged row follows, the ones passed step aside. */
export function dragShift(i: number, d: ListDrag | null, rowPx: number): number {
  if (!d) return 0;
  if (i === d.from) return d.moved;
  if (d.from < i && i <= d.to) return -rowPx;
  if (d.to <= i && i < d.from) return rowPx;
  return 0;
}

/** How far the list scrolls this frame with the finger at `y` in a box from `top` to `bottom`. */
export function autoScrollStep(y: number, top: number, bottom: number): number {
  if (y < top + AUTO_SCROLL_EDGE_PX) return -Math.ceil(AUTO_SCROLL_MAX_PX * Math.min(1, (top + AUTO_SCROLL_EDGE_PX - y) / AUTO_SCROLL_EDGE_PX));
  if (y > bottom - AUTO_SCROLL_EDGE_PX) return Math.ceil(AUTO_SCROLL_MAX_PX * Math.min(1, (y - (bottom - AUTO_SCROLL_EDGE_PX)) / AUTO_SCROLL_EDGE_PX));
  return 0;
}

interface Live {
  id: number;
  from: number;
  y0: number;
  y: number;
  scroll0: number;
  mid0: number;
  mids: number[];
  to: number;
  frame: number;
  el: HTMLElement;
  key: string | undefined;
}

export function useListDrag(opts: {
  /** The box that scrolls the list. */
  scroller: () => HTMLElement | null;
  /** The rows in list order, for lists that measure where rows sit (the queue, with its headings). */
  rows?: () => HTMLElement[];
  /** Where the row would land, given where its middle is now (in the box's content) and the rows' middles. */
  target: (from: number, mid: number, moved: number, mids: number[]) => number;
  /** The finger lifted with the row at `to`. */
  drop: (from: number, to: number, mid: number) => void;
  /** Where the list shows on screen when bars cover part of the box (client px); the box's own edges otherwise. */
  edges?: () => { top: number; bottom: number };
  /** Each row's id in list order. When the row under the finger changes or leaves (a song ends), the drag stops. */
  keys?: () => string[];
}) {
  const o = useRef(opts);
  o.current = opts;
  const live = useRef<Live | null>(null);
  const [drag, setDrag] = useState<ListDrag | null>(null);

  const measure = (g: Live) => {
    const box = o.current.scroller();
    const moved = g.y - g.y0 + (box ? box.scrollTop - g.scroll0 : 0);
    const mid = g.mid0 + moved;
    const to = o.current.target(g.from, mid, moved, g.mids);
    if (to !== g.to) {
      g.to = to;
      tap("selection");
    }
    setDrag({ from: g.from, to, moved });
    return { moved, mid, to };
  };
  /** The list moved under the drag, or the row went away: the place it would land no longer means anything. */
  const stale = (g: Live) => !g.el.isConnected || (o.current.keys ? o.current.keys()[g.from] !== g.key : false);
  const tick = () => {
    const g = live.current;
    if (!g) return;
    if (stale(g)) {
      stop();
      return;
    }
    const box = o.current.scroller();
    if (box) {
      const r = o.current.edges?.() ?? box.getBoundingClientRect();
      const step = autoScrollStep(g.y, r.top, r.bottom);
      if (step) {
        const was = box.scrollTop;
        box.scrollTop = was + step;
        if (box.scrollTop !== was) measure(g);
      }
    }
    g.frame = requestAnimationFrame(tick);
  };
  const stop = () => {
    const g = live.current;
    if (g) cancelAnimationFrame(g.frame);
    live.current = null;
    setDrag(null);
  };
  useEffect(
    () => () => {
      if (live.current) cancelAnimationFrame(live.current.frame);
    },
    [],
  );

  const handle = (index: number) => ({
    onPointerDown: (e: ReactPointerEvent<HTMLElement>) => {
      if (live.current || (e.pointerType === "mouse" && e.button !== 0)) return;
      // The handle drags up and down; it never starts the row's swipe or a scroll.
      e.stopPropagation();
      e.preventDefault();
      e.currentTarget.setPointerCapture?.(e.pointerId);
      const box = o.current.scroller();
      const scroll0 = box?.scrollTop ?? 0;
      const top = box?.getBoundingClientRect().top ?? 0;
      const contentY = (el: Element) => {
        const r = el.getBoundingClientRect();
        return r.top + r.height / 2 - top + scroll0;
      };
      const rows = o.current.rows?.() ?? [];
      const mids = rows.map(contentY);
      const own = e.currentTarget.closest("li");
      const mid0 = mids[index] ?? (own ? contentY(own) : e.clientY - top + scroll0);
      const el = e.currentTarget;
      const key = o.current.keys?.()[index];
      live.current = { id: e.pointerId, from: index, y0: e.clientY, y: e.clientY, scroll0, mid0, mids, to: index, frame: 0, el, key };
      tap("light");
      setDrag({ from: index, to: index, moved: 0 });
      live.current.frame = requestAnimationFrame(tick);
    },
    onPointerMove: (e: ReactPointerEvent<HTMLElement>) => {
      const g = live.current;
      if (!g || g.id !== e.pointerId) return;
      g.y = e.clientY;
      measure(g);
    },
    onPointerUp: (e: ReactPointerEvent<HTMLElement>) => {
      const g = live.current;
      if (!g || g.id !== e.pointerId) return;
      if (stale(g)) {
        stop();
        return;
      }
      g.y = e.clientY;
      const { mid, to } = measure(g);
      stop();
      o.current.drop(g.from, to, mid);
    },
    onPointerCancel: (e: ReactPointerEvent<HTMLElement>) => {
      if (live.current?.id === e.pointerId) stop();
    },
    onLostPointerCapture: (e: ReactPointerEvent<HTMLElement>) => {
      // Only the handle's own capture: a child losing the one the touch started with doesn't end the drag.
      if (e.target === e.currentTarget && live.current?.id === e.pointerId) stop();
    },
  });

  return { drag, handle };
}
