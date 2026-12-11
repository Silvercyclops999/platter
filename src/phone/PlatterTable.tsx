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
/** From the pivot to the stylus. */
export const ARM_REACH = 0.8;
/** The arm on its rest, off the record, in degrees turned from hanging straight down. */
export const ARM_REST_DEG = 12;

const deg = (r: number) => (r * 180) / Math.PI;

/** The arm's turn (degrees from hanging straight down) that puts the stylus `r` record diameters from the centre. */
export function armTurnForRadius(r: number): number {
  const d = Math.hypot(ARM_PIVOT.x, ARM_PIVOT.y);
  const cos = (ARM_REACH ** 2 + d ** 2 - r ** 2) / (2 * ARM_REACH * d);
  const toCentre = deg(Math.atan2(-ARM_PIVOT.y, -ARM_PIVOT.x));
  return toCentre - deg(Math.acos(Math.min(1, Math.max(-1, cos)))) - 90;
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
      <div className="ph-table__mat" />
      <div className={`ph-table__record ${playing ? "is-spinning" : ""}`} data-spinning={playing || undefined}>
        <RecordDisc
          label={{ url: artUrl(track.thumb, LABEL_CSS), sleeve: { title: track.albumTitle, artist: track.artistTitle } }}
          side={side}
          seed={track.albumId || track.id}
          sheen={false}
        />
      </div>
      <div className={`ph-table__arm ${playing ? "" : "is-lifted"}`} data-turn={turn} style={{ transform: `rotate(${turn}deg)` }}>
        <span className="ph-table__head" />
      </div>
      <div className="ph-table__base" />
    </div>
  );
});
