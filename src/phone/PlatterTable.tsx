/**
 * Now playing as a record on a turntable: the record runs off the left
 * edge of the screen with the cover as its label, turning at 33 1/3 while
 * music plays, and the tonearm sits over the groove the song has reached
 * on its side of the record. Paused, the record stops and the arm lifts
 * where it is, as a cue lever lifts it; with nothing on the side it sits on
 * its rest. The sleeve (the deck's cover) leans in the corner.
 *
 * The turning is one CSS animation on the record's layer, so a playing
 * record costs the phone no redraws; the arm moves only when the song has
 * gone far enough to shift it a tenth of a degree.
 */
import { memo } from "react";
import { RecordDisc, type RecordSide } from "../components/Record";
import { artUrl } from "../lib/backend";
import type { PlayerState, Track } from "../lib/types";
import { RECORD_R, grooveRadius, sideProgress } from "../shell/recordGeometry";
import { useRecordSide } from "../shell/useRecordSide";
import { usePlayer } from "../stores/player";
import { useSettings } from "../stores/settings";

/** The phone's own look for its pages and now playing (on unless turned off). */
export function useShelfLook(): boolean {
  return useSettings((s) => s.settings?.phoneShelfLook ?? true);
}

/* The table's layout, in record diameters from the record's centre (down is +y). */
/** Where the arm turns: up and to the right of the record. */
export const ARM_PIVOT = { x: 0.74, y: -0.45 } as const;
/** The stylus from the pivot with the arm hanging straight down: the headshell turns it a little to the side. */
export const STYLUS = { x: 0.0291, y: 0.7949 } as const;
/** From the pivot to the stylus. */
export const ARM_REACH = Math.hypot(STYLUS.x, STYLUS.y);
/** The arm on its rest, off the record, in degrees turned from hanging straight down. */
export const ARM_REST_DEG = 12;

const deg = (r: number) => (r * 180) / Math.PI;

/** The arm's turn (degrees from hanging straight down) that puts the stylus `r` record diameters from the centre. */
export function armTurnForRadius(r: number): number {
  const d = Math.hypot(ARM_PIVOT.x, ARM_PIVOT.y);
  const cos = (ARM_REACH ** 2 + d ** 2 - r ** 2) / (2 * ARM_REACH * d);
  const toCentre = deg(Math.atan2(-ARM_PIVOT.y, -ARM_PIVOT.x));
  // The arm's own turn is the stylus's, less the headshell's offset to the side.
  return toCentre - deg(Math.acos(Math.min(1, Math.max(-1, cos)))) - deg(Math.atan2(STYLUS.y, STYLUS.x));
}

/** The arm's turn: over the groove the music has reached on this side, or on its rest when the side isn't known. */
export function tableArm(side: RecordSide | null | undefined, positionMs: number): number {
  if (!side || side.current < 0) return ARM_REST_DEG;
  const total = side.durationsMs.reduce((a, b) => a + b, 0);
  const r = grooveRadius(sideProgress(side.durationsMs, side.current, positionMs), total) / (RECORD_R * 2);
  return Math.round(armTurnForRadius(r) * 10) / 10;
}

const isPlaying = (s: PlayerState | null) => s?.status === "playing" || s?.status === "loading" || s?.status === "buffering";

/** The record's label is asked for at this CSS size. */
const LABEL_CSS = 160;

type Song = Pick<Track, "id" | "albumId" | "durationMs" | "thumb" | "albumTitle" | "artistTitle">;

export const PlatterTable = memo(function PlatterTable({ track }: { track: Song }) {
  const side = useRecordSide(track);
  const playing = usePlayer((s) => isPlaying(s.state));
  const turn = usePlayer((s) => tableArm(side, s.positionMs));
  return (
    <div className="ph-table" data-testid="np-table" aria-hidden="true">
      <div className={`ph-table__mat ${playing ? "is-spinning" : ""}`} />
      <div className={`ph-table__record ${playing ? "is-spinning" : ""}`} data-spinning={playing || undefined}>
        <RecordDisc
          label={{ url: artUrl(track.thumb, LABEL_CSS), sleeve: { title: track.albumTitle, artist: track.artistTitle } }}
          side={side}
          seed={track.albumId || track.id}
          sheen={false}
        />
      </div>
      <span className="ph-table__spindle" />
      <div className="ph-table__base" />
      <div className={`ph-table__arm ${playing ? "" : "is-lifted"}`} data-turn={turn} style={{ transform: `rotate(${turn}deg)` }}>
        <TonearmArt />
      </div>
    </div>
  );
});

/**
 * The tonearm, drawn hanging straight down from its pivot: the counterweight
 * above the pivot, the tube, and the headshell with its finger lift and
 * cartridge, turned in toward the record as a real one is. One unit is a
 * hundredth of the record's diameter; the pivot is at (8, 12) and the
 * stylus at (8, 92).
 */
function TonearmArt() {
  return (
    <svg className="ph-table__arm-art" viewBox="0 0 16 92" aria-hidden="true" focusable="false">
      <defs>
        <linearGradient id="ph-arm-metal" x1="0" x2="1" y1="0" y2="0">
          <stop offset="0" stopColor="#6d7176" />
          <stop offset="0.38" stopColor="#f4f4f2" />
          <stop offset="0.62" stopColor="#b9bcbf" />
          <stop offset="1" stopColor="#55595e" />
        </linearGradient>
        <linearGradient id="ph-arm-weight" x1="0" x2="1" y1="0" y2="0">
          <stop offset="0" stopColor="#2a2b2d" />
          <stop offset="0.4" stopColor="#8d9094" />
          <stop offset="0.7" stopColor="#4a4c50" />
          <stop offset="1" stopColor="#1d1e20" />
        </linearGradient>
      </defs>
      {/* The counterweight, with its turned rings. */}
      <rect x="2.6" y="0.4" width="10.8" height="8" rx="1.6" fill="url(#ph-arm-weight)" />
      <path d="M2.8 2.6h10.4M2.8 4.4h10.4M2.8 6.2h10.4" stroke="rgba(0,0,0,0.35)" strokeWidth="0.3" />
      <rect x="6.9" y="8" width="2.2" height="4.4" fill="url(#ph-arm-metal)" />
      {/* The tube. */}
      <rect x="7.15" y="11" width="1.7" height="73" rx="0.85" fill="url(#ph-arm-metal)" />
      {/* The headshell, turned in toward the record. */}
      <g transform="rotate(-20 8 83.5)">
        <rect x="6.4" y="82" width="3.2" height="3" rx="0.6" fill="url(#ph-arm-metal)" />
        <path d="M5.3 84.6h5.4l-0.5 8.2h-4.4z" fill="#232326" />
        <path d="M5.5 84.8h5" stroke="rgba(255,255,255,0.35)" strokeWidth="0.35" />
        <path d="M10.6 85.4l4.2-1.6" stroke="url(#ph-arm-metal)" strokeWidth="0.8" strokeLinecap="round" />
        <rect x="6.1" y="88.6" width="3.8" height="3.4" rx="0.4" fill="#3a3a3e" />
        <rect x="6.6" y="89.4" width="2.8" height="0.9" rx="0.2" fill="#efe7da" opacity="0.85" />
      </g>
    </svg>
  );
}
