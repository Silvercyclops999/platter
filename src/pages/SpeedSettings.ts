/**
 * Settings, App: Speed on this device. How long Platter takes to open,
 * tapped songs to start and albums to open here, in words.
 */
import type { SpeedLine, SpeedReport } from "../lib/types";

/** 420 → "0.4 s", 1180 → "1.2 s", 12400 → "12 s". */
export function seconds(ms: number): string {
  const s = ms / 1000;
  if (s >= 10) return `${Math.round(s)} s`;
  return `${(Math.round(s * 10) / 10).toFixed(1)} s`;
}

type Kind = [line: SpeedLine | null, does: string];
const kinds = (r: SpeedReport): Kind[] => [
  [r.appOpen, "Platter opens"],
  [r.firstSound, "songs start"],
  [r.albumOpen, "albums open"],
];

/** "a", "a and b", "a, b and c". */
const joined = (v: string[]) => (v.length < 2 ? v.join("") : `${v.slice(0, -1).join(", ")} and ${v[v.length - 1]}`);

/** What's known, as one sentence of the typical or the slow times; null until there's something to say. */
function sentence(r: SpeedReport | null, say: (does: string, l: SpeedLine, first: boolean) => string): string | null {
  const known = r ? kinds(r).filter((k): k is [SpeedLine, string] => k[0] !== null) : [];
  if (!known.length) return null;
  const s = joined(known.map(([l, does], i) => say(does, l, i === 0)));
  return `${s[0].toUpperCase()}${s.slice(1)}.`;
}

/** The row's line, or null until there's something to say. */
export const speedText = (r: SpeedReport | null) => sentence(r, (does, l, first) => `${does} in ${first ? "about " : ""}${seconds(l.typicalMs)}`);

/** The slow times (one in ten is slower), for the row's More. */
export const slowText = (r: SpeedReport | null) => {
  const s = sentence(r, (does, l, first) => `${does} in ${first ? "over " : ""}${seconds(l.slowMs)}`);
  return s ? `One time in ten, ${s[0] === "P" ? s : s[0].toLowerCase() + s.slice(1)}` : "";
};
