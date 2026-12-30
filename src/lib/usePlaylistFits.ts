import { useCallback, useEffect, useRef, useState } from "react";
import { addNow } from "../stores/playlists";
import { useSettings } from "../stores/settings";
import { backend } from "./backend";
import type { Playlist, Track } from "./types";

/** Songs offered at a time. */
export const FITS_COUNT = 10;

export interface PlaylistFits {
  /** null while the first set loads; empty when there's nothing to offer. */
  songs: Track[] | null;
  /** Ten others, leaving out every one offered so far. */
  refresh: () => void;
  /** Add one: it leaves the list and isn't offered again. */
  add: (track: Track) => Promise<void>;
  refreshing: boolean;
  /** Songs were offered on this visit (so the section stays, with Refresh, once they're all added). */
  offered: boolean;
}

/**
 * "Songs that fit" a playlist: library songs in its style it doesn't have.
 * Off in Settings, or with nothing to start from, it offers nothing.
 */
export function usePlaylistFits(playlist: Pick<Playlist, "id" | "title" | "thumb"> | null, songCount: number): PlaylistFits | null {
  const on = useSettings((s) => s.settings?.playlistFits !== false);
  const id = playlist?.id ?? null;
  const active = on && !!id && songCount > 0;
  const [songs, setSongs] = useState<Track[] | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [offered, setOffered] = useState(false);
  const shown = useRef<string[]>([]);
  const seq = useRef(0);

  const load = useCallback(
    (fresh: boolean) => {
      if (!id) return;
      const n = ++seq.current;
      if (fresh) shown.current = [];
      else setRefreshing(true);
      backend.playlistFits(id, shown.current, FITS_COUNT).then(
        (got) => {
          if (n !== seq.current) return;
          shown.current = [...shown.current, ...got.map((t) => t.id)];
          if (got.length) setOffered(true);
          setSongs(got);
          setRefreshing(false);
        },
        () => {
          if (n !== seq.current) return;
          setSongs((s) => s ?? []);
          setRefreshing(false);
        },
      );
    },
    [id],
  );

  // Once per playlist (and when it gets its first song), not on every edit.
  useEffect(() => {
    setSongs(null);
    setOffered(false);
    if (active) load(true);
  }, [active, load]);

  const add = useCallback(
    async (track: Track) => {
      if (!playlist) return;
      setSongs((s) => s?.filter((t) => t.id !== track.id) ?? s);
      const ok = await addNow(playlist, [track.id]);
      if (!ok) setSongs((s) => (s && !s.some((t) => t.id === track.id) ? [track, ...s] : s));
    },
    [playlist],
  );

  if (!active) return null;
  return { songs, refresh: () => load(false), add, refreshing, offered };
}
