/**
 * What a long press on a record, playlist or artist opens: its sheet, the
 * one its More button opens on its own page. A tile only knows where it
 * leads, so a record is looked up first (it is usually already at hand).
 */
import { backend } from "../lib/backend";
import type { Route } from "../stores/router";
import { useApp } from "../stores/app";
import { phone, type ArtistRef } from "./phoneUi";

/** Opens a record's sheet by its id. */
export function openAlbumSheet(id: string) {
  void backend.albumPage(id).then(
    (p) => phone.push({ kind: "album", album: p.album }),
    () => undefined,
  );
}

/** Opens a playlist's sheet by its id (one of yours, or one you follow). */
export function openPlaylistSheet(id: string) {
  const pl = useApp.getState().playlists?.find((p) => p.id === id);
  if (pl) phone.push({ kind: "playlist", playlist: pl });
}

/** Opens an artist's sheet. */
export function openArtistSheet({ id, title, thumb }: ArtistRef) {
  phone.push({ kind: "artist", artist: { id, title, thumb } });
}

/** A long press for a tile that leads to `route` and shows `on`: records, playlists and artists have a sheet, the rest nothing. */
export function holdForRoute(route: Route, on: { title: string; thumb: string | null }): (() => void) | undefined {
  if (route.name === "album") return () => openAlbumSheet(route.id);
  if (route.name === "playlist" && !route.id.includes(":")) return () => openPlaylistSheet(route.id);
  if (route.name === "artist") return () => openArtistSheet({ id: route.id, title: on.title, thumb: on.thumb });
  return undefined;
}
