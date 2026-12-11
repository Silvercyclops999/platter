/**
 * Small history-based router (no URL): a stack of routes plus an index, so
 * back/forward work like a browser. Scroll offsets per entry live in MainView.
 */
import { create } from "zustand";
import type { HomeShelfId, ReleaseSection } from "../lib/types";
import { fullWindow, useFullWindow } from "./fullWindow";

export type LibraryTab = "artists" | "albums" | "playlists";

/** The Stats page's tabs. */
export type StatsTab = "overview" | "recaps" | "wrapped" | "diary" | "compare";

export type Route =
  | { name: "home" }
  | { name: "search"; query?: string }
  /** Wide library; a tab opens it filtered to that type. */
  | { name: "library"; tab?: LibraryTab }
  /** An artist page, filtered to one era when `era` is set (Back clears it). */
  | { name: "artist"; id: string; era?: string }
  /** An artist's whole discography, optionally filtered to one release type (or `custom:<name>`). `catalogue`: `id` is a MusicBrainz id of an artist outside the library. */
  | { name: "discography"; id: string; type?: ReleaseSection | `custom:${string}`; catalogue?: boolean }
  /** Every version of a song on one timeline (`id`: any of its versions). */
  | { name: "lineage"; id: string }
  /** One era of an artist (ARCHIVE_ERA). */
  | { name: "era"; id: string; era: string }
  /** An album; `tab: "sleeve"` opens its Sleeve notes. */
  | { name: "album"; id: string; tab?: "sleeve" }
  | { name: "playlist"; id: string }
  /** Liked Songs. */
  | { name: "liked" }
  /** Your Library > Songs: every song as a table. */
  | { name: "songs" }
  /** Settings, or one of its pages (an integration or a tool with its own page); `row` opens where that row is. */
  | { name: "settings"; page?: import("../pages/settingsMeta").PageId; row?: string; section?: import("../pages/settingsMeta").GroupName }
  /** What was played here, by day and listening session. */
  | { name: "recents" }
  /** New releases by followed artists (the top bar's bell). */
  | { name: "whatsNew" }
  /** New releases on MusicBrainz from followed and most played artists. */
  | { name: "releaseRadar" }
  /** Lyrics for the playing song: never a page, it opens the expanded view in lyrics mode. */
  | { name: "lyrics" }
  /** A Home shelf's "Show all" grid. */
  | { name: "homeShelf"; shelf: HomeShelfId }
  /** An artist page shelf's "Show all" grid. */
  | { name: "artistShelf"; id: string; shelf: "appearsOn" | "fansAlsoLike" }
  /** A made-for-you mix (Daily Mix, daylist, a genre mix...). */
  | { name: "mix"; id: string }
  /** Song or artist radio: `track:<id>` or `artist:<id>`. */
  | { name: "radio"; seed: string }
  /** Bookmarked songs and pages. */
  | { name: "bookmarks" }
  /** Listening stats: a tab, optionally one month's range, or a friend to compare with. */
  | { name: "stats"; tab?: StatsTab; month?: string; friend?: string }
  /** Your profile: who you are, this month's listening, playlists and friends. */
  | { name: "profile" }
  /** A year's Top Songs list, or All-Time without a year. */
  | { name: "topSongs"; year?: number }
  /** Library import: the reports and review queue, one imported list (`list:<id>`), or the Missing songs (`missing`). */
  | { name: "import"; view?: string }
  /** Bring in music from another app: one page, three steps. */
  | { name: "bring" }
  /** The library doctor: things worth fixing in the library. */
  | { name: "doctor" }
  /** Songs and playlists that left the server lately. */
  | { name: "gone" }
  /** Sync to a device: drives and players music is copied to. */
  | { name: "devices" }
  /** The sound map: songs placed by how they sound; `album` picks that record's songs. */
  | { name: "soundMap"; album?: string }
  /** The library as record crates, on one kind's tab. */
  | { name: "crates"; kind?: import("../lib/types").CrateKind }
  /** One crate: a label, producer, studio, era, year or genre. */
  | { name: "crate"; kind: import("../lib/types").CrateKind; key: string }
  /** An artist that isn't in the library (MusicBrainz artist id). */
  | { name: "catalogueArtist"; mbid: string }
  /** An album that isn't in the library (MusicBrainz release group id). */
  | { name: "catalogueAlbum"; id: string }
  /** Artists like the ones played most that aren't in the library. */
  | { name: "newToYou" }
  /** What was played on today's date in earlier years. */
  | { name: "onThisDay" }
  /** Albums owned on vinyl, CD or cassette, and what a Discogs import found. */
  | { name: "shelf" }
  /** The listening diary; `edit` opens one entry's editor. */
  | { name: "diary"; edit?: string }
  /** Create a Blend: pick people to combine tastes with. */
  | { name: "blendNew" }
  /** Everything in the library a person is credited on (from sleeve notes and file tags). */
  | { name: "credits"; person: string }
  /** Every mix made for you, and where radio starts. */
  | { name: "mixes" }
  /** The archive: demos, mixtapes and unreleased albums (the library with that filter on). */
  | { name: "archive" }
  /** Downloads: Settings, Downloads and devices (on the phone too; what's downloaded is in Library). */
  | { name: "downloads" }
  /** Help as a page (the phone; a computer opens its help panel instead): the list, or one page and section. */
  | { name: "help"; slug?: string; anchor?: string };

export interface HistoryEntry {
  key: number;
  route: Route;
}

interface RouterState {
  entries: HistoryEntry[];
  index: number;
  navigate: (route: Route) => void;
  /** Update the current entry in place (e.g. search query, library tab). */
  replace: (route: Route) => void;
  back: () => void;
  forward: () => void;
  reset: (route?: Route) => void;
  /** Forget every history entry for a page that's gone (Back and Forward skip it). */
  drop: (route: Route) => void;
}

let seq = 1;
/** When the last page change was asked for (performance.now()), for speed. */
let navAt = -Infinity;
/** When the last page change (go, back or forward) was asked for. */
export const lastNavAt = () => navAt;
const entry = (route: Route): HistoryEntry => ({ key: seq++, route });

export function sameRoute(a: Route, b: Route): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** Going to a page (or back, or forward) leaves the expanded view. */
function leaveExpanded() {
  if (useFullWindow.getState().open) void fullWindow.close();
}

export const useRouter = create<RouterState>()((set, get) => ({
  entries: [entry({ name: "home" })],
  index: 0,
  navigate: (route) => {
    if (route.name === "lyrics") return fullWindow.open("lyrics");
    navAt = performance.now();
    leaveExpanded();
    const { entries, index } = get();
    if (sameRoute(entries[index].route, route)) return;
    const next = entries.slice(0, index + 1);
    next.push(entry(route));
    // Keep history bounded.
    const trimmed = next.length > 100 ? next.slice(next.length - 100) : next;
    set({ entries: trimmed, index: trimmed.length - 1 });
  },
  replace: (route) => {
    if (route.name === "lyrics") return fullWindow.open("lyrics");
    const { entries, index } = get();
    const next = [...entries];
    next[index] = { ...next[index], route };
    set({ entries: next });
  },
  back: () => {
    navAt = performance.now();
    leaveExpanded();
    const { index } = get();
    if (index > 0) set({ index: index - 1 });
  },
  forward: () => {
    navAt = performance.now();
    leaveExpanded();
    const { index, entries } = get();
    if (index < entries.length - 1) set({ index: index + 1 });
  },
  reset: (route = { name: "home" }) => {
    if (route.name === "lyrics") {
      fullWindow.open("lyrics");
      route = { name: "home" };
    } else leaveExpanded();
    set({ entries: [entry(route)], index: 0 });
  },
  drop: (route) => {
    const { entries, index } = get();
    const kept = entries.filter((e) => !sameRoute(e.route, route));
    if (kept.length === entries.length) return;
    // The entry that was showing, or the nearest one before it that stays.
    const before = entries.slice(0, index + 1).filter((e) => !sameRoute(e.route, route)).length;
    const next = kept.length ? kept : [entry({ name: "home" })];
    set({ entries: next, index: Math.max(0, Math.min(before - 1, next.length - 1)) });
  },
}));

export const useCurrentEntry = () => useRouter((s) => s.entries[s.index]);
export const useCanGoBack = () => useRouter((s) => s.index > 0);
export const useCanGoForward = () => useRouter((s) => s.index < s.entries.length - 1);

/** Imperative helpers for non-React code (shortcuts, context menus). */
export const nav = {
  go: (route: Route) => useRouter.getState().navigate(route),
  back: () => useRouter.getState().back(),
  forward: () => useRouter.getState().forward(),
};
