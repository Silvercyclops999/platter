/**
 * Songs tapped that the library didn't have. The core gets each one through
 * Lidarr and plays it when it's here (docs/IPC.md `lidarr_tap`); this keeps
 * the latest one for Now playing's "Getting it" line, from `lidarr://tap`.
 */
import { create } from "zustand";
import { backend } from "../lib/backend";
import type { AppError, Tap, TapInput, TapOutcome, TapPhase } from "../lib/types";
import { upsertRequest } from "./requests";
import { toast } from "./toasts";

interface TapsState {
  /** The latest tap, while it's on its way or playing from the download. */
  current: Tap | null;
}

export const useTaps = create<TapsState>(() => ({ current: null }));

/** Still coming: the player shows it in place of the seek bar. */
export function getting(t: Tap | null | undefined): t is Tap {
  return !!t && t.wanted && (t.phase === "searching" || t.phase === "downloading" || t.phase === "waiting" || t.phase === "importing" || t.phase === "failed");
}

/** The line in place of the seek bar. */
export function gettingLabel(phase: TapPhase, progress: number | null, message: string | null = null): string {
  switch (phase) {
    case "searching":
      return "Searching";
    case "downloading":
      return progress != null ? `Downloading ${progress}%` : "Downloading";
    case "waiting":
      if (message?.startsWith("Comes out")) return "Not out yet";
      if (message?.startsWith("It's downloaded, but Lidarr isn't sure")) return "Needs a look";
      return !message || /^(Nobody|Nothing|Every copy)/.test(message) ? "Not found yet" : "Waiting";
    case "importing":
      return "Ready in a moment";
    case "playing":
    case "ready":
      return "Ready";
    case "failed":
      return "Didn't come through";
  }
}

/** Nothing moves until something changes, so the line can be put away. */
export function stuck(t: Tap): boolean {
  return t.phase === "waiting" || t.phase === "failed";
}

/** How far the line is filled, 0 to 1. */
export function gettingFill(phase: TapPhase, progress: number | null): number {
  switch (phase) {
    case "searching":
      return 0.04;
    case "downloading":
      return 0.08 + 0.84 * ((progress ?? 0) / 100);
    case "importing":
      return 0.96;
    case "playing":
    case "ready":
      return 1;
    default:
      return 0;
  }
}

/** Notices already shown, per tap: "failed" and "retry". */
const told = new Map<string, Set<string>>();

/** A notice when a tap fails or Platter starts over with another copy, once each. */
function tell(t: Tap) {
  if (!t.message) return;
  const kind = t.phase === "failed" ? "failed" : /couldn't be imported|copy was broken/.test(t.message) && t.phase === "searching" ? "retry" : null;
  const seen = told.get(t.id) ?? new Set<string>();
  if (!kind || seen.has(kind)) return;
  if (kind === "failed") toast.error(`${t.title} didn't come through. ${t.message}`);
  else toast.info(`${t.title}: ${t.message}`);
  seen.add(kind);
  told.set(t.id, seen);
}

function show(t: Tap) {
  tell(t);
  const cur = useTaps.getState().current;
  if (t.wanted) useTaps.setState({ current: t });
  else if (cur?.id === t.id) useTaps.setState({ current: { ...t } });
}

let listening: Promise<unknown> | null = null;

/** Follow the core's taps (once). */
export function followTaps() {
  if (listening) return;
  listening = backend.listen("lidarr://tap", (t) => show(t));
}

/** Clear the line (the user dismissed a failed or waiting tap). */
export function dismissTap() {
  useTaps.setState({ current: null });
}

/**
 * "Get another copy": delete the download Lidarr wants added by hand, and
 * look for another. True once the old copy is dealt with.
 */
export async function anotherCopy(requestId: string, downloadId: string, title: string): Promise<boolean> {
  try {
    const r = await backend.lidarrAnotherCopy(requestId, downloadId);
    upsertRequest(r);
    // The core's own word on the tap, when it has one, comes as an event.
    const cur = useTaps.getState().current;
    if (cur?.requestId === requestId && cur.blocked === downloadId) {
      const phase = r.state === "failed" ? "failed" : r.state === "queued" ? "waiting" : "searching";
      useTaps.setState({ current: { ...cur, phase, message: phase === "searching" ? null : r.message, progress: null, blocked: null } });
    }
    if (r.state === "failed") toast.error(r.message || `Couldn't get another copy of ${title}`);
    else toast.info(`Looking for another copy of ${title}`);
    return true;
  } catch (e) {
    toast.error(errText(e) || `Couldn't get another copy of ${title}. Try again in a moment`);
    return false;
  }
}

let sent = 0;
const SENDING = "sending-";

/** A tap as it shows while the core is still answering. */
function sending(input: TapInput): Tap {
  sent += 1;
  return {
    id: `${SENDING}${sent}`,
    title: input.title,
    artist: input.artist,
    album: input.album ?? "",
    releaseGroupId: input.releaseGroupId ?? "",
    thumb: input.thumb ?? null,
    durationMs: input.durationMs ?? null,
    phase: "searching",
    progress: null,
    message: null,
    requestId: "",
    timings: { foundMs: null, downloadedMs: null, playingMs: null, inLibraryMs: null },
    wanted: true,
    fromDownload: false,
  };
}

const errText = (e: unknown) => (e && typeof e === "object" && "message" in e ? String((e as AppError).message) : "");

/**
 * Tap a song the library doesn't have. Resolves with the outcome; `needs`
 * means the caller shows the request dialog (the very first request, or a
 * check said no). On a server someone shares with you, the tap requests it
 * from the owner instead, and that's said here.
 */
export async function tapToPlay(input: TapInput): Promise<TapOutcome | null> {
  followTaps();
  // Shown at once: every check runs before the core answers, which takes a
  // few seconds (longer away from home).
  const before = useTaps.getState().current;
  const early = sending(input);
  useTaps.setState({ current: early });
  const putBack = () => {
    if (useTaps.getState().current === early) useTaps.setState({ current: before?.id.startsWith(SENDING) ? null : before });
  };
  try {
    const out = await backend.lidarrTap(input);
    if (out.tap) show(out.tap);
    putBack();
    if (out.needs?.kind === "requested") {
      // Someone the server is shared with: the tap asked its owner.
      toast.info(`Requested ${input.album ?? input.title}. You'll hear when it's here`);
      return { ...out, needs: null };
    }
    return out;
  } catch (e) {
    putBack();
    toast.error(errText(e) || `Couldn't get ${input.title}. Try again in a moment`);
    return null;
  }
}
