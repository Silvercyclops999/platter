/**
 * Settings, App: Speed on this device. How long tapped songs take to start
 * and albums take to open here, in words.
 */
import type { SpeedLine, SpeedReport } from "../lib/types";

/** 420 → "0.4 s", 1180 → "1.2 s", 12400 → "12 s". */
export function seconds(ms: number): string {
  const s = ms / 1000;
  if (s >= 10) return `${Math.round(s)} s`;
  return `${(Math.round(s * 10) / 10).toFixed(1)} s`;
}

/** The row's line, or null until there's something to say. */
export function speedText(r: SpeedReport | null): string | null {
  if (!r) return null;
  const parts: [string, SpeedLine][] = [];
  if (r.firstSound) parts.push(["Songs start", r.firstSound]);
  if (r.albumOpen) parts.push([parts.length ? "albums open" : "Albums open", r.albumOpen]);
  if (!parts.length) return null;
  const usual = parts.map(([what, l]) => `${what} in ${seconds(l.typicalMs)}`).join(" and ");
  const slow = parts.map(([, l]) => seconds(l.slowMs)).join(" and ");
  return `${usual}, most times. One in ten takes over ${slow}.`;
}
