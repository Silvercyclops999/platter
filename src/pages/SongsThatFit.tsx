import { Play, RefreshCw } from "lucide-react";
import { Art } from "../components/Art";
import { openContextMenu } from "../components/ContextMenu";
import { trackMenuItems } from "../components/TrackRow";
import { formatDuration, trackArtistLine } from "../lib/format";
import type { Playlist } from "../lib/types";
import { usePlaylistFits } from "../lib/usePlaylistFits";
import { player } from "../stores/player";

/**
 * "Songs that fit": at the end of your own playlist, songs from the library
 * in its style that it doesn't have. Add puts one in; Refresh brings others.
 */
export function SongsThatFit({ playlist, songCount }: { playlist: Playlist; songCount: number }) {
  const fits = usePlaylistFits(playlist, songCount);
  if (!fits || (fits.songs && fits.songs.length === 0 && !fits.offered)) return null;
  const { songs } = fits;
  const playFrom = (id: string) => void player.playTracks(songs!.map((t) => t.id), id);
  return (
    <section className="pl-finder pl-fits" aria-labelledby="pl-fits-title" aria-busy={!songs || fits.refreshing}>
      <div className="pl-finder__head">
        <div>
          <h2 id="pl-fits-title" className="pl-finder__title pl-fits__title">
            Songs that fit
          </h2>
          <p className="pl-fits__sub">From your library, in the style of this playlist</p>
        </div>
      </div>
      {songs && songs.length === 0 && <p className="pl-finder__none">That's all for now. Refresh for others.</p>}
      <ul className="pl-finder__list" aria-label="Songs that fit">
        {songs
          ? songs.map((t) => (
              <li
                key={t.id}
                className="pl-finder__row"
                onDoubleClick={() => playFrom(t.id)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  openContextMenu(`Options for ${t.title}`, trackMenuItems(t), e);
                }}
              >
                <button type="button" className="pl-fits__play" aria-label={`Play ${t.title}`} onClick={() => playFrom(t.id)}>
                  <Art path={t.thumb} size={40} />
                  <Play size={18} fill="currentColor" aria-hidden="true" className="pl-fits__play-icon" />
                </button>
                <div className="pl-finder__text">
                  <div className="pl-finder__song truncate">{t.title}</div>
                  <div className="pl-finder__artist truncate">{trackArtistLine(t)}</div>
                </div>
                <div className="pl-finder__album truncate">{t.albumTitle}</div>
                <span className="pl-finder__dur tabular">{formatDuration(t.durationMs)}</span>
                <button type="button" className="pl-finder__add" aria-label={`Add ${t.title} to ${playlist.title}`} onClick={() => void fits.add(t)}>
                  Add
                </button>
              </li>
            ))
          : Array.from({ length: 4 }, (_, i) => <li key={i} className="pl-finder__row pl-fits__wait" aria-hidden="true" />)}
      </ul>
      {songs && (
        <button type="button" className="see-more pl-fits__refresh" disabled={fits.refreshing} onClick={fits.refresh}>
          <RefreshCw size={14} aria-hidden="true" />
          Refresh
        </button>
      )}
    </section>
  );
}
