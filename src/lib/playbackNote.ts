/**
 * What the player is held up by, in a few words, shown where the artist or
 * the times are. Waiting for the server is said at once; loading only when
 * it takes a while, so a normal start never flashes it.
 */
import { useEffect, useState } from "react";
import { usePlayer } from "../stores/player";

export const WAITING_NOTE = "Waiting for a connection";
export const LOADING_NOTE = "Loading";
/** Loading for less than this isn't mentioned. */
export const LOADING_AFTER_MS = 3_000;

export function usePlaybackNote(): string | null {
  const waiting = usePlayer((s) => !!s.state?.waiting);
  // Which song is loading, so the next one starts its own count.
  const loading = usePlayer((s) => {
    const st = s.state;
    return st && !st.waiting && (st.status === "loading" || st.status === "buffering") ? (st.track?.id ?? "") : null;
  });
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    if (loading === null) return;
    const t = setTimeout(() => setSlow(true), LOADING_AFTER_MS);
    return () => clearTimeout(t);
  }, [loading]);
  if (waiting) return WAITING_NOTE;
  return slow && loading !== null ? LOADING_NOTE : null;
}
