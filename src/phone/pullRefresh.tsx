/**
 * Pull to refresh, on Home and Library: at the top of the page, a pull down
 * draws the page after the finger at half its pace and turns the arrow
 * above it; past the mark (a light tick) letting go asks the server for
 * anything new and reloads the page, the arrow spinning until it's done.
 * Short of the mark the page slides back. A page scrolled away from its
 * top scrolls as usual.
 */
import { RefreshCw } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { tap } from "./bits";
import { reduced } from "./motion";

/** The page follows the finger at this share of its pace. */
export const PULL_PACE = 0.5;
/** Letting go with the page pulled this far refreshes. */
export const PULL_REFRESH_PX = 64;
/** And it never comes further than this. */
export const PULL_MAX_PX = 110;
/** While it refreshes, the page waits this far down with the arrow spinning. */
export const PULL_HOLD_PX = 52;
/** The arrow spins at least this long, so a quick refresh still shows. */
export const REFRESH_MIN_MS = 700;

/** How far the page sits for a finger `dy` down from where it pressed. */
export function pullDistance(dy: number): number {
  return Math.max(0, Math.min(PULL_MAX_PX, dy * PULL_PACE));
}

/** Where a touch is left alone: what has its own drag. */
const OWN_PULL = ".ph-lib-index, .ph-handle, .ph-seek, [role=slider], input, textarea, select, [data-no-pull]";

type Phase = "idle" | "pulling" | "armed" | "refreshing" | "settling";

/** Sliding back takes this long. */
const SETTLE_MS = 300;

/**
 * Pull to refresh on a page: put `ref` on the box that scrolls. `refresh`
 * resolves once there's something new to show (or nothing).
 */
export function usePullRefresh(refresh: () => Promise<unknown>) {
  const [el, ref] = useState<HTMLElement | null>(null);
  const [phase, setPhase] = useState<Phase>("idle");
  const [pull, setPull] = useState(0);
  const run = useRef(refresh);
  run.current = refresh;
  const busy = useRef(false);
  const settleTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(settleTimer.current), []);
  useEffect(() => {
    const settle = () => {
      setPull(0);
      setPhase("settling");
      clearTimeout(settleTimer.current);
      settleTimer.current = setTimeout(() => setPhase("idle"), SETTLE_MS);
    };
    if (!el) return;
    let g: { x0: number; y0: number; claimed: boolean | null; d: number } | null = null;
    const start = (e: TouchEvent) => {
      // A second finger joins a pull that is under way: the pull carries on.
      if (g?.claimed) return;
      const t = e.touches[0];
      // What has its own drag (the A to Z index, a slider, a handle) never pulls the page.
      const own = e.target instanceof Element && e.target.closest(OWN_PULL);
      g = !own && !busy.current && t && e.touches.length === 1 && el.scrollTop <= 0 ? { x0: t.clientX, y0: t.clientY, claimed: null, d: 0 } : null;
    };
    const move = (e: TouchEvent) => {
      const t = e.touches[0];
      if (!g || !t) return;
      const dx = t.clientX - g.x0;
      const dy = t.clientY - g.y0;
      if (g.claimed === null) {
        if (Math.hypot(dx, dy) < 8) return;
        g.claimed = dy > 0 && dy > Math.abs(dx) * 1.2 && el.scrollTop <= 0;
        if (!g.claimed) {
          g = null;
          return;
        }
        // A new pull while the last one slides back carries on from here.
        clearTimeout(settleTimer.current);
      }
      if (e.cancelable) e.preventDefault();
      const d = pullDistance(dy);
      const was = g.d >= PULL_REFRESH_PX;
      g.d = d;
      if (d >= PULL_REFRESH_PX && !was) tap("light");
      setPull(d);
      setPhase(d >= PULL_REFRESH_PX ? "armed" : "pulling");
    };
    const end = (e: TouchEvent) => {
      // One finger of two lifted: the pull ends with the last.
      if (g?.claimed && e.touches.length > 0) return;
      const s = g;
      g = null;
      if (!s?.claimed) return;
      if (s.d < PULL_REFRESH_PX) return settle();
      busy.current = true;
      setPull(PULL_HOLD_PX);
      setPhase("refreshing");
      const wait = new Promise((r) => setTimeout(r, REFRESH_MIN_MS));
      void Promise.all([run.current().catch(() => undefined), wait]).then(() => {
        busy.current = false;
        settle();
      });
    };
    el.addEventListener("touchstart", start, { passive: true });
    el.addEventListener("touchmove", move, { passive: false });
    // The system took the touch (a call, Control Centre): nothing refreshes.
    const cancel = () => {
      const s = g;
      g = null;
      if (s?.claimed) settle();
    };
    el.addEventListener("touchend", end);
    el.addEventListener("touchcancel", cancel);
    return () => {
      el.removeEventListener("touchstart", start);
      el.removeEventListener("touchmove", move);
      el.removeEventListener("touchend", end);
      el.removeEventListener("touchcancel", cancel);
    };
  }, [el]);
  return { phase, pull, ref };
}

/** The arrow above a pulled page and the class and style the page wears meanwhile. */
export function pullProps({ phase, pull }: { phase: Phase; pull: number }) {
  return {
    className: `can-refresh ${phase !== "idle" ? "is-pulling" : ""} ${phase === "pulling" || phase === "armed" ? "is-following" : ""}`,
    style: { "--ph-pull": `${reduced() ? 0 : pull}px` } as CSSProperties,
  };
}

export function PullMark({ phase, pull }: { phase: Phase; pull: number }) {
  if (phase === "idle" || phase === "settling") return null;
  const turn = Math.min(1, pull / PULL_REFRESH_PX);
  return (
    <div className={`ph-pull is-${phase}`} role={phase === "refreshing" ? "status" : undefined} aria-label={phase === "refreshing" ? "Refreshing" : undefined}>
      <RefreshCw size={20} aria-hidden="true" className={phase === "refreshing" ? "ph-spin" : undefined} style={phase === "refreshing" ? undefined : { transform: `rotate(${turn * 270}deg)`, opacity: 0.35 + turn * 0.65 }} />
    </div>
  );
}
