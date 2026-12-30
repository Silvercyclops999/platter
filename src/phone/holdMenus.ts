/**
 * What a long press on a record or playlist tile opens: its sheet, the one
 * its More button opens on its own page. A tile only knows where it leads,
 * so the record is looked up first (it is usually already at hand).
 */
import { backend } from "../lib/backend";
import type { Route } from "../stores/router";
import { useApp } from "../stores/app";
import { phone } from "./phoneUi";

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

/** A long press for a tile that leads to `route`: records and playlists have a sheet, the rest nothing. */
export function holdForRoute(route: Route): (() => void) | undefined {
  if (route.name === "album") return () => openAlbumSheet(route.id);
  if (route.name === "playlist" && !route.id.includes(":")) return () => openPlaylistSheet(route.id);
  return undefined;
}
