import { qualityLabel } from "../lib/format";
import type { ConnectionKind, MobileQuality, Settings, StreamQuality, Track } from "../lib/types";

/** The relay never streams above this (same as the core). */
export const RELAY_MAX_KBPS = 128;

const kbps = (q: StreamQuality | undefined): number | null => (!q || q === "original" ? null : Number(q));

/** Below this a lossless file plays as it is on the phone's Automatic (same as the core). */
export const AUTO_ORIGINAL_UNDER_KBPS = 1500;
const LOSSLESS = new Set(["flac", "alac", "wav", "pcm", "aiff", "ape", "wavpack", "wv", "tta", "dsd"]);

/** The phone's away-from-home cap for one song (null: the file as it is). */
function phoneCap(q: MobileQuality, track: Pick<Track, "codec" | "bitrate">): number | null {
  if (q === "auto") {
    const lossless = LOSSLESS.has((track.codec ?? "").toLowerCase());
    return lossless && (track.bitrate ?? Infinity) < AUTO_ORIGINAL_UNDER_KBPS ? null : 320;
  }
  return kbps(q);
}

/**
 * What is actually streamed for `track`: the file as it is, or an MP3
 * transcode at the connection's cap. Mirrors the core's rule: home quality on
 * the local connection, away quality on remote access, and the relay capped
 * at 128 kbps. Files already at or under the cap play untouched. On a
 * phone (`phone`), away from home follows the phone's own choice.
 */
export function streamQuality(
  track: Pick<Track, "codec" | "bitDepth" | "sampleRate" | "bitrate">,
  connection: ConnectionKind | null | undefined,
  settings: (Pick<Settings, "qualityHome" | "qualityAway"> & Partial<Pick<Settings, "phoneMobileQuality">>) | null,
  phone = false,
): string | null {
  const home = kbps(settings?.qualityHome);
  const away = phone ? phoneCap(settings?.phoneMobileQuality ?? "auto", track) : kbps(settings?.qualityAway);
  const cap = connection === "remote" ? away : connection === "relay" ? Math.min(away ?? RELAY_MAX_KBPS, RELAY_MAX_KBPS) : home;
  if (cap === null || (track.bitrate != null && track.bitrate <= cap)) return qualityLabel(track);
  return `MP3 ${cap}`;
}
