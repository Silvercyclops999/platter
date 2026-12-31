/**
 * Add songs to one of your playlists from the phone: search the library and
 * tap + on each song to add it. The sheet stays open while you add, and a
 * song the playlist already has shows a check instead.
 */
import { Check, CirclePlus, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Art } from "../components/Art";
import { backend } from "../lib/backend";
import { trackArtistLine } from "../lib/format";
import type { Playlist, Track } from "../lib/types";
import { useLoad } from "../lib/useLoad";
import { addNow } from "../stores/playlists";
import { SheetFrame, tap } from "./bits";
import { phone } from "./phoneUi";

/** Wait after the last letter before searching. */
export const ADD_SEARCH_MS = 150;
/** Songs shown for a search. */
export const ADD_SEARCH_LIMIT = 30;

export function AddSongsSheet({ playlist }: { playlist: Playlist }) {
  const [query, setQuery] = useState("");
  // Each answer keeps the words it was for, so an old one never shows under new words.
  const [found, setFound] = useState<{ q: string; songs: Track[]; failed: boolean } | null>(null);
  // Added while the sheet is open, so the check shows before the page reloads.
  const [added, setAdded] = useState<ReadonlySet<string>>(new Set());
  const page = useLoad(() => backend.playlistPage(playlist.id), [playlist.id]);
  const have = new Set(page.data?.tracks.map((t) => t.id) ?? []);
  // Until the playlist's songs are known, + waits, so nothing is added twice.
  const ready = !!page.data;
  const seq = useRef(0);

  useEffect(() => {
    const q = query.trim();
    const n = ++seq.current;
    if (!q) return;
    const t = setTimeout(() => {
      backend.search({ query: q, filter: "songs", limit: ADD_SEARCH_LIMIT }).then(
        (r) => n === seq.current && setFound({ q, songs: r.songs, failed: false }),
        () => n === seq.current && setFound({ q, songs: [], failed: true }),
      );
    }, ADD_SEARCH_MS);
    return () => clearTimeout(t);
  }, [query]);

  const add = async (t: Track) => {
    if (!ready || have.has(t.id) || added.has(t.id)) return;
    tap("success");
    setAdded((s) => new Set(s).add(t.id));
    const ok = await addNow(playlist, [t.id]);
    if (!ok) setAdded((s) => new Set([...s].filter((x) => x !== t.id)));
  };

  const q = query.trim();
  const songs = found && found.q === q ? found.songs : null;
  const failed = !!found && found.q === q && found.failed;
  return (
    <SheetFrame title="Add to this playlist" subtitle={playlist.title} onClose={phone.pop} tall className="ph-add-songs">
      <label className="ph-field">
        <Search size={18} aria-hidden="true" />
        <input
          type="search"
          className="ph-field__input"
          placeholder="Search for songs"
          aria-label="Search for songs"
          enterKeyHint="search"
          autoFocus
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </label>
      {!q && <p className="ph-rows__note">Find songs in your library and tap + to add them.</p>}
      {page.error && !page.data && (
        <button type="button" className="ph-row ph-row--text" onClick={page.retry}>
          Couldn't load this playlist's songs. Try again
        </button>
      )}
      {q && songs && songs.length === 0 && (
        <p className="ph-rows__note" role="status">
          {failed ? "Couldn't search right now. Try again in a moment." : `No songs match "${q}".`}
        </p>
      )}
      {q && songs && songs.length > 0 && (
        <ul className="ph-songs" aria-label="Songs found">
          {songs.map((t) => {
            const already = have.has(t.id) || added.has(t.id);
            return (
              <li key={t.id} className="ph-song">
                <div className="ph-song__main">
                  <Art path={t.thumb} size={48} sleeve={{ title: t.albumTitle, artist: t.artistTitle }} />
                  <span className="ph-row__text">
                    <span className="ph-row__title">{t.title}</span>
                    <span className="ph-row__sub">{trackArtistLine(t)}</span>
                  </span>
                </div>
                <button
                  type="button"
                  className={`ph-icon-btn ${already ? "ph-add-songs__done" : ""}`}
                  aria-label={already ? `${t.title} is in ${playlist.title}` : `Add ${t.title} to ${playlist.title}`}
                  aria-disabled={already || !ready}
                  onClick={() => void add(t)}
                >
                  {already ? <Check size={22} aria-hidden="true" /> : <CirclePlus size={24} aria-hidden="true" />}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </SheetFrame>
  );
}
