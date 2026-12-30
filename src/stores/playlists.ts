/**
 * Playlist editing in the UI: create, add (with the duplicate check),
 * remove with undo, delete, duplicate, and which dialogs are open. Every
 * change goes to the core (docs/IPC.md "Playlist editing"); the core then
 * sends `library://changed` and pages refetch.
 */
import { create } from "zustand";
import { addToShared, isShared } from "./circle";
import { backend } from "../lib/backend";
import type { KeptPlaylist, Playlist, RemovedItem } from "../lib/types";
import { useLibraryView } from "./library";
import { nav, useRouter } from "./router";
import { useSettings } from "./settings";
import { toast, useToasts } from "./toasts";
import { errorMessage, failText } from "../lib/errorText";

export interface DuplicateAsk {
  playlist: Playlist;
  trackIds: string[];
  /** The songs from `trackIds` the playlist already has. */
  duplicates: string[];
}

export interface RemoveAsk {
  playlist: Playlist;
  itemIds: string[];
  /** Every row id on the page, in order (for undo). */
  order: string[];
}

interface PlaylistUi {
  /** The playlist page shows this playlist's name as a field with focus (just created). */
  renameId: string | null;
  /** Edit details dialog for this playlist. */
  editing: Playlist | null;
  /** Delete confirmation for this playlist. */
  deleting: Playlist | null;
  /** "Already added" dialog. */
  duplicate: DuplicateAsk | null;
  /** "Remove N songs?" confirmation (Delete key). */
  removing: RemoveAsk | null;
  set: (p: Partial<Omit<PlaylistUi, "set">>) => void;
}

export const usePlaylistUi = create<PlaylistUi>()((set) => ({
  renameId: null,
  editing: null,
  deleting: null,
  duplicate: null,
  removing: null,
  set: (p) => set(p),
}));

const UNDO_MS = 8000;


/** The playlist last picked in "Add to playlist", kept on this device. */
const LAST_KEY = "platter.lastPlaylist.v1"; // gitleaks:allow (localStorage key name, not a secret)

export function lastPlaylistId(): string | null {
  try {
    return localStorage.getItem(LAST_KEY);
  } catch {
    return null;
  }
}

function rememberLastPlaylist(id: string) {
  try {
    localStorage.setItem(LAST_KEY, id);
  } catch {
    // Storage refused (a private window): the menu just doesn't offer it.
  }
}

const songs = (n: number) => (n === 1 ? "1 song" : `${n} songs`);

/**
 * Make a playlist. Without songs it opens with the name ready to type over;
 * with songs (from "Add to playlist") it stays where you are and says so.
 */
export async function createPlaylist(opts: { trackIds?: string[]; title?: string; open?: boolean } = {}): Promise<Playlist | null> {
  const ids = opts.trackIds ?? [];
  try {
    const p = await backend.playlistCreate(opts.title, ids);
    useLibraryView.getState().touch("playlist", p.id);
    if (opts.open ?? ids.length === 0) {
      usePlaylistUi.getState().set({ renameId: p.id });
      nav.go({ name: "playlist", id: p.id });
    }
    if (ids.length) toast.info(`Added to ${p.title}`, { path: p.thumb, kind: "playlist" });
    return p;
  } catch (e) {
    toast.error(failText(`Couldn't create the playlist`, e));
    return null;
  }
}

/** Add songs at the end. Asks first when some are already there (Settings). */
export async function addToPlaylist(playlist: Playlist, trackIds: string[]): Promise<void> {
  if (!trackIds.length) return;
  rememberLastPlaylist(playlist.id);
  // Someone else's playlist: the songs go to its owner.
  if (isShared(playlist.id)) {
    await addToShared(playlist, trackIds);
    return;
  }
  const ask = useSettings.getState().settings?.playlistAskDuplicates ?? true;
  if (ask) {
    try {
      const duplicates = await backend.playlistDuplicates(playlist.id, trackIds);
      if (duplicates.length) {
        usePlaylistUi.getState().set({ duplicate: { playlist, trackIds, duplicates } });
        return;
      }
    } catch {
      /* the add below says what went wrong */
    }
  }
  await addNow(playlist, trackIds);
}

/** Add without asking. */
export async function addNow(playlist: Pick<Playlist, "id" | "title" | "thumb">, trackIds: string[]): Promise<boolean> {
  if (!trackIds.length) return false;
  try {
    const p = await backend.playlistAdd(playlist.id, trackIds);
    useLibraryView.getState().touch("playlist", p.id);
    toast.info(`Added to ${p.title}`, { path: p.thumb ?? playlist.thumb, kind: "playlist" });
    return true;
  } catch (e) {
    toast.error(failText(`Couldn't add to ${playlist.title}`, e));
    return false;
  }
}

/** The "Already added" dialog's answer. */
export function answerDuplicate(choice: "all" | "new" | "none") {
  const ask = usePlaylistUi.getState().duplicate;
  usePlaylistUi.getState().set({ duplicate: null });
  if (!ask || choice === "none") return;
  const dup = new Set(ask.duplicates);
  const ids = choice === "all" ? ask.trackIds : ask.trackIds.filter((t) => !dup.has(t));
  void addNow(ask.playlist, ids);
}

/**
 * Put removed rows back where they were: each run of neighbouring rows goes
 * back after the row that was before it (`order` is the list before removal).
 */
export async function restoreRows(playlistId: string, removed: RemovedItem[], order: string[]): Promise<void> {
  const sorted = [...removed].sort((a, b) => a.index - b.index);
  const runs: RemovedItem[][] = [];
  for (const r of sorted) {
    const last = runs[runs.length - 1];
    if (last && last[last.length - 1].index === r.index - 1) last.push(r);
    else runs.push([r]);
  }
  for (const run of runs) {
    const before = order[run[0].index - 1];
    const ids = run.map((r) => r.trackId);
    await backend.playlistAdd(playlistId, ids, before ? { after: before } : { top: true });
  }
}

/** Remove rows at once, with Undo in the toast. */
export async function removeRows(playlist: Playlist, itemIds: string[], order: string[]): Promise<void> {
  if (!itemIds.length) return;
  try {
    const removed = await backend.playlistRemove(playlist.id, itemIds);
    if (!removed.length) return;
    useToasts.getState().push(
      {
        kind: "info",
        message: removed.length === 1 ? `Removed from ${playlist.title}` : `Removed ${songs(removed.length)} from ${playlist.title}`,
        action: {
          label: "Undo",
          run: () => {
            restoreRows(playlist.id, removed, order).catch((e) => toast.error(failText(`Couldn't put them back`, e)));
          },
        },
      },
      UNDO_MS,
    );
  } catch (e) {
    toast.error(failText(`Couldn't remove from ${playlist.title}`, e));
  }
}

/** Ask before removing (the Delete key). */
export function askRemove(playlist: Playlist, itemIds: string[], order: string[]) {
  if (itemIds.length) usePlaylistUi.getState().set({ removing: { playlist, itemIds, order } });
}

export async function confirmRemove() {
  const ask = usePlaylistUi.getState().removing;
  usePlaylistUi.getState().set({ removing: null });
  if (!ask) return;
  await removeRows(ask.playlist, ask.itemIds, ask.order);
}

export function askDelete(playlist: Playlist) {
  usePlaylistUi.getState().set({ deleting: playlist });
}

export async function confirmDelete() {
  const p = usePlaylistUi.getState().deleting;
  usePlaylistUi.getState().set({ deleting: null });
  if (!p) return;
  // Leave its page first, so the page doesn't see it vanish.
  const { entries, index } = useRouter.getState();
  const r = entries[index]?.route;
  if (r?.name === "playlist" && r.id === p.id) nav.go({ name: "home" });
  try {
    const kept = await backend.playlistDelete(p.id);
    void loadDeletedPlaylists();
    if (kept == null) {
      toast.info(`Deleted ${p.title}`);
      return;
    }
    useToasts.getState().push({ kind: "info", message: `Deleted ${p.title}`, action: { label: "Undo", run: () => void bringBack(kept) } }, UNDO_MS);
  } catch (e) {
    toast.error(failText(`Couldn't delete ${p.title}`, e));
  }
}

/** Deleted playlists still kept (Settings, Library and lyrics), newest first; null until loaded. */
export const useDeletedPlaylists = create<{ list: KeptPlaylist[] | null }>(() => ({ list: null }));

export async function loadDeletedPlaylists(): Promise<void> {
  try {
    useDeletedPlaylists.setState({ list: await backend.playlistsDeleted() });
  } catch {
    // Settings shows no row; nothing else depends on it.
  }
}

/** Make a deleted playlist again and open it. */
export async function bringBack(keptId: number): Promise<void> {
  try {
    const { playlist, leftOut } = await backend.playlistBringBack(keptId);
    useLibraryView.getState().touch("playlist", playlist.id);
    toast.info(
      leftOut > 0
        ? `Brought back ${playlist.title}. ${songs(leftOut)} ${leftOut === 1 ? "isn't" : "aren't"} in your library any more.`
        : `Brought back ${playlist.title}`,
    );
    nav.go({ name: "playlist", id: playlist.id });
  } catch (e) {
    toast.error(failText("Couldn't bring it back", e));
  }
  void loadDeletedPlaylists();
}

/** A new, ordinary playlist with the same songs (also how a smart playlist is kept as it is now). */
export async function duplicatePlaylist(p: Playlist): Promise<void> {
  try {
    const page = await backend.playlistPage(p.id);
    const copy = await backend.playlistCreate(`${p.title} (copy)`.slice(0, 100), page.tracks.map((t) => t.id));
    useLibraryView.getState().touch("playlist", copy.id);
    toast.info(`Made ${copy.title}`);
  } catch (e) {
    toast.error(failText(`Couldn't copy ${p.title}`, e));
  }
}

/** Save the songs as a playlist file or a text list where the user picks; a failed write says why. */
export async function savePlaylistFile(title: string, trackIds: string[]): Promise<void> {
  try {
    const name = await backend.playlistSaveFile(title, trackIds);
    if (name) toast.info(`Saved ${name}`);
  } catch (e) {
    toast.error(errorMessage(e) || "Couldn't save the playlist file");
  }
}

export function editDetails(p: Playlist) {
  usePlaylistUi.getState().set({ editing: p });
}

/** Rename (from the name field on a new playlist or the dialog). */
export async function savePlaylistDetails(p: Playlist, details: { title?: string; summary?: string }): Promise<boolean> {
  try {
    await backend.playlistUpdate(p.id, details);
    return true;
  } catch (e) {
    toast.error(failText(`Couldn't save`, e));
    return false;
  }
}
