/**
 * Speed on this device, in the browser mock: a few believable times to
 * start with, and album pages add theirs as they open.
 */
import type { SpeedKind, SpeedLine, SpeedReport } from "../types";

const KEEP = 50;
const MAX_MS = 60_000;
const MIN_SAMPLES = 3;

function summary(times: number[]): SpeedLine | null {
  if (times.length < MIN_SAMPLES) return null;
  const v = [...times].sort((a, b) => a - b);
  const at = (p: number) => v[Math.ceil(((v.length - 1) * p) / 100)];
  return { typicalMs: at(50), slowMs: at(90), count: v.length };
}

const START: Record<SpeedKind, number[]> = {
  firstSound: [420, 380, 510, 640, 450, 1180, 470],
  albumOpen: [140, 160, 120, 210, 150],
};

export class MockSpeed {
  times: Record<SpeedKind, number[]> = { firstSound: [...START.firstSound], albumOpen: [...START.albumOpen] };

  /** Back to the starting times (tests). */
  reset(): void {
    this.times = { firstSound: [...START.firstSound], albumOpen: [...START.albumOpen] };
  }

  mark(kind: SpeedKind, ms: number): void {
    if (kind !== "albumOpen") throw { kind: "internal", message: "first sound is measured by the player" };
    if (!(ms >= 0 && ms <= MAX_MS)) return;
    const l = this.times[kind];
    l.push(Math.round(ms));
    while (l.length > KEEP) l.shift();
  }

  report(): SpeedReport {
    return { firstSound: summary(this.times.firstSound), albumOpen: summary(this.times.albumOpen) };
  }
}
