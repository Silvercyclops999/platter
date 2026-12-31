/**
 * What Home says before the library has ever arrived (the first sync after
 * signing in, or the server out of reach before it), instead of "No music
 * yet". Shared by the computer's and the phone's Home.
 */
import type { Health, SyncStatus } from "./types";

export interface FirstRunNote {
  kind: "arriving" | "unreachable";
  title: string;
  text: string;
  /** What to check, in order. */
  steps: string[];
  /** The first sync's count, while it runs. */
  progress?: { done: number; total: number; what: string };
  /** Whether a Try again button helps. */
  retry: boolean;
  /** Try again starts the library sync (it stopped before the music came) rather than looking for the server. */
  resync?: boolean;
}

const WHAT: Partial<Record<SyncStatus["phase"], string>> = { artists: "artists", albums: "albums", tracks: "songs" };

/**
 * The note for a library that has never synced, or null once it has (or
 * while the state isn't known yet). `device` is "computer" or "phone".
 */
export function firstRunNote(sync: SyncStatus | null, health: Health | null, device: "computer" | "phone"): FirstRunNote | null {
  if (!sync || sync.lastSyncAt != null || !health) return null;
  const server = health.serverName?.trim() || "your server";
  if (health.banner?.kind === "noMusicLibrary")
    return {
      kind: "unreachable",
      title: `${server} has no music library`,
      text: "Platter plays the Music libraries in Plex, and this server has none yet.",
      steps: ["In Plex, add a library, choose Music, and point it at the folder with your music. It shows up here by itself."],
      retry: true,
    };
  if (sync.phase !== "idle" || (!health.cachedOnly && health.status !== "offline")) {
    const what = WHAT[sync.phase];
    return {
      kind: "arriving",
      title: "Getting your music",
      text: `From ${server}. Albums show up here as they come in. A big library can take a few minutes the first time.`,
      steps: [],
      progress: what && sync.total > 0 ? { done: sync.done, total: sync.total, what } : undefined,
      // Connected, nothing running and still nothing synced: the first look
      // stopped (or hasn't started), so offer to start it.
      retry: sync.phase === "idle",
      resync: sync.phase === "idle",
    };
  }
  const kind = health.banner?.kind;
  if (kind === "noInternet")
    return { kind: "unreachable", title: `This ${device} is offline`, text: "Your music shows up here as soon as it's back online.", steps: [], retry: false };
  if (kind === "goneOffline")
    return { kind: "unreachable", title: "You chose Go offline", text: "Turn off Go offline in Settings and Platter gets your music.", steps: [], retry: false };
  if (kind === "starting" || kind === "updating")
    return { kind: "unreachable", title: `${server} is starting`, text: "Your music shows up here once it's ready. Nothing to do.", steps: [], retry: false };
  if (kind === "filesUnavailable")
    return {
      kind: "unreachable",
      title: "Your music files aren't available",
      text: `${server} is up, but it can't read your music files.`,
      steps: ["Check that the drive or share your music is on is connected and turned on."],
      retry: true,
    };
  if (kind === "localNetwork" && health.banner)
    return { kind: "unreachable", title: `Can't reach ${server}`, text: health.banner.message, steps: [], retry: true };
  return {
    kind: "unreachable",
    title: `Can't reach ${server}`,
    text: "Platter keeps trying by itself. Your music shows up here once it connects.",
    steps: [
      "Check that the computer running Plex is on, and that Plex is running on it.",
      `Not at home? In Plex's settings, turn on Remote Access so this ${device} can reach it from anywhere.`,
    ],
    retry: true,
  };
}

/** "1,240 of 3,000 albums". */
export function progressText(p: NonNullable<FirstRunNote["progress"]>): string {
  return `${p.done.toLocaleString()} of ${p.total.toLocaleString()} ${p.what}`;
}
