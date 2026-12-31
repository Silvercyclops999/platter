/**
 * A playlist (or Liked Songs) on the phone: a compact header so a long list
 * starts sooner, genre pills from the songs' own genres that narrow the
 * list in place, and the songs, each with the shared song sheet. Smart
 * playlists made here, playlists shared with you and Blends open the same
 * way, each from its own page data.
 */
import { CirclePlus, GripVertical, MoreHorizontal, Pause, Play, RotateCw, Shuffle } from "lucide-react";
import { Art } from "../../components/Art";
import { LikedCover } from "../../components/LikedCover";
import { phone } from "../phoneUi";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { PhoneDownload } from "../PhoneDownload";
import { ListDownloadingFor } from "../DownloadMark";
import { backend } from "../../lib/backend";
import { formatLongDuration, trackArtistLine } from "../../lib/format";
import { usePlaylistFits } from "../../lib/usePlaylistFits";
import type { DownloadKind, Playlist, Track } from "../../lib/types";
import { useLoad } from "../../lib/useLoad";
import { BlendCover } from "../../pages/BlendPage";
import { useContextState } from "../../pages/cards";
import { playBlend, playShared, useCircle } from "../../stores/circle";
import { player, usePlayer } from "../../stores/player";
import { BackBar, PageFailed, PageLoading, SONG_ROW_PX, SONGS_WHOLE, SongRow, countLine } from "./common";
import { VirtualRows } from "../../components/VirtualRows";
import { tap } from "../bits";
import { PhoneShuffleToggle } from "./kit";
import { dragShift, evenTarget, useListDrag } from "../listDrag";
import { failText } from "../../lib/errorText";
import { toast } from "../../stores/toasts";

/** Genre pills shown. */
export const GENRE_PILLS = 6;

/** The genres most songs carry, most first. */
export function topGenres(tracks: Track[], n = GENRE_PILLS): string[] {
  const count = new Map<string, number>();
  for (const t of tracks) for (const g of t.genres ?? []) count.set(g, (count.get(g) ?? 0) + 1);
  return [...count.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, n)
    .map(([g]) => g);
}

export function PhonePlaylist({ id }: { id: string }) {
  if (id.startsWith("smart:")) return <PhoneSmartPlaylist key={id} id={id} />;
  if (id.startsWith("shared:")) return <PhoneSharedPlaylist key={id} id={id} />;
  if (id.startsWith("blend:")) return <PhoneBlend key={id} id={id} />;
  return <PhoneOwnPlaylist id={id} />;
}

/** The list with the row at `from` moved to `to` (counted in the list without it). */
export function moved<T>(list: T[], from: number, to: number): T[] {
  const next = list.slice();
  const [it] = next.splice(from, 1);
  next.splice(to, 0, it);
  return next;
}

function PhoneOwnPlaylist({ id }: { id: string }) {
  const loaded = useLoad(() => backend.playlistPage(id), [id]);
  const { error, retry } = loaded;
  const { isContext, playing } = useContextState("playlist", id);
  // A move shows at once; the page reloads with the server's order after.
  const [optimistic, setOptimistic] = useState<{ tracks: Track[]; itemIds: string[] } | null>(null);
  useEffect(() => setOptimistic(null), [loaded.data]);
  if (error && !loaded.data) return <PageFailed what="this playlist" retry={retry} framed />;
  if (!loaded.data) return <PageLoading />;
  const data = optimistic ? { ...loaded.data, ...optimistic } : loaded.data;
  const order = data.itemIds;
  const reorder = (from: number, to: number) => {
    if (from === to) return;
    const itemIds = moved(data.itemIds, from, to);
    setOptimistic({ tracks: moved(data.tracks, from, to), itemIds });
    backend.playlistMove(data.playlist.id, [data.itemIds[from]], to === 0 ? null : itemIds[to - 1]).catch((e: unknown) => {
      setOptimistic(null);
      toast.error(failText("Couldn't move the song", e));
    });
  };
  return (
    <SongList
      title={data.playlist.title}
      cover={<Art path={data.playlist.thumb} fluid requestSize={400} kind="playlist" />}
      kindLine={data.playlist.smart ? "Smart playlist" : undefined}
      sheet={data.playlist}
      tracks={data.tracks}
      here={isContext}
      playing={playing}
      shuffle={<PhoneShuffleToggle id={data.playlist.id} kind="playlist" name={data.playlist.title} />}
      download={<PhoneDownload kind="playlist" id={data.playlist.id} title={data.playlist.title} trackIds={() => data.tracks.map((t) => t.id)} />}
      dl={{ kind: "playlist", id: data.playlist.id }}
      play={(start, shuffle, ids) => void player.playPlaylist(data.playlist.id, start, shuffle, ids)}
      inPlaylist={(i) => ({ playlist: data.playlist, itemId: data.itemIds[i], order })}
      footer={data.playlist.smart ? undefined : <PhoneSongsThatFit playlist={data.playlist} songCount={data.tracks.length} />}
      reorder={data.playlist.smart ? undefined : reorder}
      addSongs={data.playlist.smart || /^smart:/.test(data.playlist.id) ? undefined : () => (tap("selection"), phone.push({ kind: "addSongs", playlist: data.playlist }))}
    />
  );
}

export function PhoneLiked() {
  const { data, error, retry } = useLoad(() => backend.likedPage(), []);
  const { isContext, playing } = useContextState("liked", "liked");
  if (error && !data) return <PageFailed what="Liked Songs" retry={retry} framed />;
  if (!data) return <PageLoading />;
  return (
    <SongList
      title="Liked Songs"
      cover={<LikedCover size={176} />}
      tracks={data.tracks}
      here={isContext}
      playing={playing}
      shuffle={<PhoneShuffleToggle id="liked" kind="liked" name="Liked Songs" />}
      download={<PhoneDownload kind="liked" id="" title="Liked Songs" />}
      dl={{ kind: "liked", id: "" }}
      play={(start, shuffle, ids) => void player.playLiked(start, ids, shuffle)}
    />
  );
}

/**
 * Whether a list played as plain songs (smart, shared, Blend) is the one
 * playing: the queue holds songs and the current one is in this list.
 */
export function useSongsHere(ids: string[]): { here: boolean; playing: boolean } {
  const here = usePlayer((s) => {
    const now = s.state?.track?.id;
    return s.state?.queue.context?.kind === "tracks" && !!now && ids.includes(now);
  });
  const playing = usePlayer((s) => here && (s.state?.status === "playing" || s.state?.status === "buffering" || s.state?.status === "loading"));
  return { here, playing };
}

/** Loads again when `version` moves, keeping the list on screen meanwhile. */
function useReloadOn(version: number, reload: () => void) {
  const seen = useRef(version);
  useEffect(() => {
    if (seen.current === version) return;
    seen.current = version;
    reload();
  }, [version, reload]);
}

/** Shuffle for a list played as plain songs: plays it once in a new order. */
function ShuffleOnce({ ids, play }: { ids: string[]; play: (ids: string[]) => void }) {
  return (
    <button
      type="button"
      className="ph-icon-btn"
      aria-label="Shuffle play"
      disabled={!ids.length}
      onClick={() => {
        tap("selection");
        play(shuffled(ids));
      }}
    >
      <Shuffle size={24} aria-hidden="true" />
    </button>
  );
}

/** A new order for `ids` (Fisher-Yates). */
export function shuffled<T>(ids: T[], random: () => number = Math.random): T[] {
  const out = [...ids];
  for (let i = out.length - 1; i > 0; i--) {
    const j = Math.floor(random() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

/** A smart playlist made on this device: the songs its rules find, kept fresh when they change. */
function PhoneSmartPlaylist({ id }: { id: string }) {
  const { data, error, retry } = useLoad(() => backend.smartPage(id), [id]);
  useEffect(() => {
    let un: (() => void) | undefined;
    let alive = true;
    void backend
      .listen("smart://changed", retry)
      .then((u) => (alive ? (un = u) : u()))
      .catch(() => undefined);
    return () => {
      alive = false;
      un?.();
    };
  }, [retry]);
  const ids = useMemo(() => data?.tracks.map((t) => t.id) ?? [], [data]);
  const { here, playing } = useSongsHere(ids);
  if (error && !data) return <PageFailed what="this smart playlist" retry={retry} framed />;
  if (!data) return <PageLoading />;
  const pl = data.playlist;
  return (
    <SongList
      title={pl.title}
      cover={<Art path={null} fluid requestSize={400} kind="playlist" />}
      kindLine="Smart playlist"
      sheet={{ id: pl.id, title: pl.title, smart: true, trackCount: pl.trackCount, durationMs: pl.durationMs, thumb: null }}
      tracks={data.tracks}
      here={here}
      playing={playing}
      shuffle="once"
      play={(start, _shuffle, only) => void player.playTracks(only ?? ids, start)}
      empty="No songs match these rules right now."
    />
  );
}

/** A playlist someone shared with you: the songs you have, and a line for the ones you don't. */
function PhoneSharedPlaylist({ id }: { id: string }) {
  const { data, error, retry } = useLoad(() => backend.collabPage(id), [id]);
  useReloadOn(useCircle((s) => s.version), retry);
  const tracks = useMemo(() => data?.rows.flatMap((r) => (r.track ? [r.track] : [])) ?? [], [data]);
  const ids = useMemo(() => tracks.map((t) => t.id), [tracks]);
  const { here, playing } = useSongsHere(ids);
  if (error && !data) return <PageFailed what="this playlist" retry={retry} framed />;
  if (!data) return <PageLoading />;
  const s = data.summary;
  const missing = data.rows.length - tracks.length;
  const thumb = tracks.find((t) => t.thumb)?.thumb ?? null;
  return (
    <SongList
      title={s.title}
      cover={<Art path={thumb} fluid requestSize={400} kind="playlist" />}
      kindLine={s.role === "owner" ? "Shared playlist" : `Shared by ${s.owner.name}`}
      sheet={{ id: s.id, title: s.title, smart: false, trackCount: data.rows.length, durationMs: data.durationMs, thumb }}
      tracks={tracks}
      here={here}
      playing={playing}
      shuffle="once"
      play={(start, _shuffle, only) => void (only ? player.playTracks(only, start) : playShared(id, start))}
      note={missing > 0 ? `${countLine(missing, "song")} ${missing === 1 ? "isn't" : "aren't"} in your library.` : undefined}
      empty={s.gone ? "This playlist isn't shared with you any more." : "No songs here yet."}
    />
  );
}

/** A Blend: everyone's taste taking turns, made again each day. */
function PhoneBlend({ id }: { id: string }) {
  const { data, error, retry } = useLoad(() => backend.blendPage(id), [id]);
  useReloadOn(useCircle((s) => s.version), retry);
  const live = useCircle((s) => s.view.blends.find((b) => b.id === id) ?? null);
  const tracks = useMemo(() => data?.rows.map((r) => r.track) ?? [], [data]);
  const ids = useMemo(() => tracks.map((t) => t.id), [tracks]);
  const { here, playing } = useSongsHere(ids);
  if (error && !data) return <PageFailed what="this Blend" retry={retry} framed />;
  if (!data) return <PageLoading />;
  const s = live ?? data.summary;
  return (
    <SongList
      title={s.title}
      cover={<BlendCover people={s.people} size={176} />}
      kindLine="Blend"
      sheet={{ id: s.id, title: s.title, smart: false, trackCount: tracks.length, durationMs: data.durationMs, thumb: null }}
      tracks={tracks}
      here={here}
      playing={playing}
      shuffle="once"
      play={(start, _shuffle, only) => void (only ? player.playTracks(only, start) : playBlend(id, start))}
      empty="Nothing in this Blend yet. It fills in as everyone listens."
    />
  );
}

function SongList({
  title,
  cover,
  kindLine,
  sheet,
  tracks,
  here,
  playing,
  shuffle,
  download,
  dl,
  play,
  inPlaylist,
  note,
  empty,
  footer,
  reorder,
  addSongs,
}: {
  /** The songs can be put in another order (a playlist of yours): its menu has Change the order. */
  reorder?: (from: number, to: number) => void;
  /** Opens the sheet that searches for songs to add (a playlist of yours). */
  addSongs?: () => void;
  title: string;
  cover: ReactNode;
  /** What kind of list this is, ahead of the count ("Smart playlist"). */
  kindLine?: string;
  /** The playlist the More sheet is for. */
  sheet?: Playlist;
  tracks: Track[];
  /** This list is what's playing. */
  here: boolean;
  playing: boolean;
  /** The shuffle control, or "once" for a list played as plain songs. */
  shuffle: ReactNode | "once";
  download?: ReactNode;
  /** The list's download, so its songs show the waiting arrow while it's under way. */
  dl?: { kind: DownloadKind; id: string };
  play: (startTrackId: string | undefined, shuffle: boolean | undefined, trackIds?: string[]) => void;
  inPlaylist?: (index: number) => import("../phoneUi").InPlaylist;
  note?: string;
  /** Said in place of the songs when there are none. */
  empty?: string;
  /** Under the songs (Songs that fit). */
  footer?: ReactNode;
}) {
  const [genre, setGenre] = useState<string | null>(null);
  const [editOn, setEditing] = useState(false);
  const canEdit = !!reorder && tracks.length > 1;
  // Down to one song, there is nothing to move: changing the order ends by itself.
  const editing = editOn && canEdit;
  const genres = useMemo(() => topGenres(tracks), [tracks]);
  const rows = useMemo(() => tracks.map((t, i) => ({ t, i })).filter(({ t }) => !genre || (t.genres ?? []).includes(genre)), [tracks, genre]);
  const total = tracks.reduce((n, t) => n + t.durationMs, 0);
  const ids = genre ? rows.map((r) => r.t.id) : undefined;
  const page = useRef<HTMLDivElement>(null);
  const done = useRef<HTMLButtonElement>(null);
  const more = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!canEdit) setEditing(false);
  }, [canEdit]);
  // Focus follows: to Done on the way in, back to the menu button on the way out.
  const was = useRef(false);
  useEffect(() => {
    if (editing === was.current) return;
    was.current = editing;
    (editing ? done : more).current?.focus({ preventScroll: true });
  }, [editing]);
  const setOrdering = (on: boolean) => {
    // The order is the whole list's: a genre filter steps aside while it changes.
    setGenre(null);
    setEditing(on);
    // The header goes and comes back, so the list starts from the top either way.
    page.current?.scrollTo?.({ top: 0 });
  };
  // Changing the order is a page of its own: the songs with their handles, and Done in the bar.
  if (editing && reorder)
    return (
      <div ref={page} className="ph-page ph-playlist">
        <BackBar
          title={title}
          after={-1}
          right={
            <button type="button" ref={done} className="ph-text-btn ph-playlist__done" onClick={() => (tap("selection"), setOrdering(false))}>
              Done
            </button>
          }
        />
        <p className="ph-playlist__hint">Drag a song by its handle to move it.</p>
        <EditRows tracks={tracks} reorder={reorder} />
      </div>
    );
  return (
    <div ref={page} className="ph-page ph-playlist">
      <BackBar title={title} after={200} />
      <header className="ph-playlist__head">
        <div className="ph-playlist__cover">{cover}</div>
        <h1 className="ph-playlist__title">{title}</h1>
        <p className="ph-playlist__count tabular">
          {kindLine ? `${kindLine}, ` : ""}
          {countLine(tracks.length, "song")}, {formatLongDuration(total)}
        </p>
        {note && <p className="ph-playlist__count">{note}</p>}
      </header>
      <div className="ph-actions">
        <div className="ph-actions__left">
          {download}
          {addSongs && (
            <button type="button" className="ph-icon-btn" aria-label={`Add songs to ${title}`} onClick={addSongs}>
              <CirclePlus size={24} aria-hidden="true" />
            </button>
          )}
          {sheet && (
            <button type="button" ref={more} className="ph-icon-btn" aria-label={`More for ${title}`} onClick={() => phone.push({ kind: "playlist", playlist: sheet, onReorder: canEdit ? () => setOrdering(true) : undefined })}>
              <MoreHorizontal size={24} aria-hidden="true" />
            </button>
          )}
        </div>
        <div className="ph-actions__right">
          {shuffle === "once" ? <ShuffleOnce ids={rows.map((r) => r.t.id)} play={(order) => play(order[0], undefined, order)} /> : shuffle}
          <button
            type="button"
            className="ph-play ph-play--page"
            aria-label={playing ? "Pause" : `Play ${title}`}
            disabled={!tracks.length}
            onClick={() => (playing || (here && !genre) ? void player.toggle() : play(undefined, undefined, ids))}
          >
            {playing ? <Pause size={28} fill="currentColor" aria-hidden="true" /> : <Play size={28} fill="currentColor" aria-hidden="true" />}
          </button>
        </div>
      </div>
      {genres.length > 1 && (
        <div className="ph-pills ph-pills--scroll" role="group" aria-label="Genres">
          {genres.map((g) => (
            <button key={g} type="button" className={`ph-chip ${genre === g ? "is-on" : ""}`} aria-pressed={genre === g} onClick={() => (tap("selection"), setGenre(genre === g ? null : g))}>
              {g}
            </button>
          ))}
        </div>
      )}
      {!tracks.length && addSongs ? (
        <div className="ph-empty" role="status">
          <p className="ph-empty__title">Nothing here yet</p>
          <button type="button" className="ph-chip" onClick={addSongs}>
            <CirclePlus size={16} aria-hidden="true" />
            Find songs for this playlist
          </button>
        </div>
      ) : !tracks.length && empty ? (
        <div className="ph-empty" role="status">
          <p className="ph-empty__title">{empty}</p>
        </div>
      ) : (
        <ListDownloadingFor item={dl}>
          <ul className="ph-songs" aria-label="Songs">
            {/* A long list (All Music, a big playlist) draws only the rows near the screen, so it opens at once. */}
            <VirtualRows
              count={rows.length}
              rowHeight={SONG_ROW_PX}
              from={SONGS_WHOLE}
              scroller=".ph-page"
              renderRow={(n) => {
                const { t, i } = rows[n];
                return <SongRow key={`${t.id}:${i}`} track={t} onPlay={() => play(t.id, undefined, ids)} inPlaylist={inPlaylist?.(i)} />;
              }}
            />
          </ul>
        </ListDownloadingFor>
      )}
      {footer}
    </div>
  );
}

/** "Songs that fit" under your own playlist: tap one to play from there, + to add it. */
function PhoneSongsThatFit({ playlist, songCount }: { playlist: Playlist; songCount: number }) {
  const fits = usePlaylistFits(playlist, songCount);
  if (!fits || !fits.songs || (fits.songs.length === 0 && !fits.offered)) return null;
  const ids = fits.songs.map((t) => t.id);
  return (
    <section className="ph-fits" aria-labelledby="ph-fits-title" aria-busy={fits.refreshing}>
      <h2 id="ph-fits-title" className="ph-shelf__title ph-fits__title">
        Songs that fit
      </h2>
      <p className="ph-fits__sub">{fits.songs.length ? "From your library, in the style of this playlist" : "That's all for now. Refresh for others."}</p>
      <ul className="ph-songs" aria-label="Songs that fit">
        {fits.songs.map((t) => (
          <SongRow
            key={t.id}
            track={t}
            onPlay={() => void player.playTracks(ids, t.id)}
            action={
              <button
                type="button"
                className="ph-icon-btn"
                aria-label={`Add ${t.title} to ${playlist.title}`}
                onClick={() => {
                  tap("success");
                  void fits.add(t);
                }}
              >
                <CirclePlus size={24} aria-hidden="true" />
              </button>
            }
          />
        ))}
      </ul>
      <button type="button" className="ph-chip ph-fits__refresh" disabled={fits.refreshing} onClick={() => (tap("selection"), fits.refresh())}>
        <RotateCw size={14} aria-hidden="true" />
        Refresh
      </button>
    </section>
  );
}

/**
 * A playlist's songs while their order changes: each with its handle, dragged up or down to
 * a new place (the list scrolls by itself near the top and bottom). Taps
 * and swipes rest meanwhile; the whole list is drawn, so a row dragged a
 * long way never leaves the screen's list.
 */
function EditRows({ tracks, reorder }: { tracks: Track[]; reorder: (from: number, to: number) => void }) {
  const list = useRef<HTMLUListElement>(null);
  // A row keeps its key when it moves (a song in twice is told apart by which copy it is), so focus stays on it.
  const seen = new Map<string, number>();
  const keys = tracks.map((t) => {
    const n = seen.get(t.id) ?? 0;
    seen.set(t.id, n + 1);
    return `${t.id}:${n}`;
  });
  const { drag, handle } = useListDrag({
    keys: () => keys,
    scroller: () => list.current?.closest<HTMLElement>(".ph-page") ?? null,
    target: (from, _mid, movedPx) => evenTarget(from, movedPx, tracks.length, SONG_ROW_PX),
    // Between the bar at the top and the player and tabs at the bottom.
    edges: () => {
      const page = list.current?.closest<HTMLElement>(".ph-page");
      const r = page?.getBoundingClientRect() ?? { top: 0, bottom: window.innerHeight };
      const bar = page?.querySelector(".ph-backbar")?.getBoundingClientRect();
      const dock = document.querySelector(".ph-dock")?.getBoundingClientRect();
      return { top: Math.max(r.top, bar?.bottom ?? r.top), bottom: Math.min(r.bottom, dock?.top ?? r.bottom) };
    },
    drop: (from, to) => {
      if (to !== from) tap("selection");
      reorder(from, to);
    },
  });
  return (
    <ul ref={list} className="ph-songs ph-songs--edit" aria-label="Songs, to put in order">
      {tracks.map((t, i) => {
        const shift = dragShift(i, drag, SONG_ROW_PX);
        const dragging = drag?.from === i;
        return (
          <li
            key={keys[i]}
            className={`ph-song ph-song--edit ${dragging ? "is-dragging" : ""} ${drag && !dragging ? "is-making-room" : ""}`}
            style={shift ? { transform: `translateY(${shift}px)` } : undefined}
          >
            <span className="ph-song__main">
              <Art path={t.thumb} size={48} sleeve={{ title: t.albumTitle, artist: t.artistTitle }} />
              <span className="ph-row__text">
                <span className="ph-row__title">{t.title}</span>
                <span className="ph-row__sub">{trackArtistLine(t)}</span>
              </span>
            </span>
            <span
              className="ph-handle"
              role="button"
              tabIndex={0}
              aria-label={`Move ${t.title}`}
              {...handle(i)}
              onKeyDown={(e) => {
                if (e.key === "ArrowUp" && i > 0) reorder(i, i - 1);
                if (e.key === "ArrowDown" && i < tracks.length - 1) reorder(i, i + 1);
              }}
            >
              <GripVertical size={20} aria-hidden="true" />
            </span>
          </li>
        );
      })}
    </ul>
  );
}
