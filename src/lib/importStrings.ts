/**
 * Every word the library import screens use for the services people import
 * from. Service names appear only here, as plain names of sources and in
 * the steps for getting the file, so they are easy to check in one place.
 */
import type { ImportSourceId } from "./importTypes";

export interface ImportSourceText {
  id: ImportSourceId;
  /** The source's name in Settings and reports. */
  name: string;
  /** How to get the file. */
  help: string;
  /** One line, when `help` is longer (Settings shows `help` behind its "?"). */
  short?: string;
  /** A note under the help, when there's something to know. */
  note?: string;
}

export const IMPORT_SOURCES: ImportSourceText[] = [
  {
    id: "streaming",
    name: "Spotify",
    help:
      'On spotify.com open Account > Privacy settings, tick "Account data" (library and playlists) and "Extended streaming history" (everything you ever played), request them, then pick the zips from the emails (usually a few days, up to 30).',
    short: "Request your account data and streaming history, then pick the zips they email.",
    note: "Private session plays and podcasts are left out. Only the song, when it played and for how long are kept.",
  },
  {
    id: "streaming-account",
    name: "Spotify, from your account",
    help:
      "Connect your account to bring in your liked songs, saved albums, followed artists and the playlists you made or collaborate on, right away, with each song's ISRC for exact matching. Spotify asks you to make a free developer app of your own first, which needs Premium. Press Connect: the page to make it opens, and Platter gives you each thing to paste and takes the Client ID back.",
    short: "Connect your account to bring in your liked songs, albums and playlists right away.",
    note: "Your listening history and playlists other people made come from the account data zip above.",
  },
  {
    id: "transfer",
    name: "Tidal, Deezer, Amazon Music, SoundCloud",
    help:
      "Use a free transfer tool (TuneMyMusic or Soundiiz) to export your library to a CSV file, then pick that file here.",
    short: "Export your library to a CSV with a free transfer tool, then pick it.",
    note: "The transfer tool sees your library while it makes the file.",
  },
  {
    id: "lists",
    name: "CSV or M3U list",
    help: "Pick any CSV or M3U with at least artist and title columns.",
  },
  {
    id: "apple",
    name: "Apple Music",
    help: "In the Music app on a Mac or iTunes on Windows, choose File > Library > Export Library, then pick the XML file it saves. Loved songs come in as liked songs, with your own playlists.",
    short: "Export your library from the Music app (File > Library > Export Library), then pick the XML file.",
  },
];

/** Bring music over, step 1: where it comes from, and how to get the file. */
export interface BringChoice {
  id: "streaming" | "apple" | "youtube" | "lastfm" | "lists";
  name: string;
  /** One line on how to get the file. */
  how: string;
  /** A page to start from, when there is one. */
  link?: { label: string; url: string };
  /** Said under the steps when it's worth knowing. */
  note?: string;
}

export const BRING_CHOICES: BringChoice[] = [
  {
    id: "streaming",
    name: "Spotify",
    how: 'Your listening history comes in a file, and so does the rest if you don\'t have Premium. Request "Account data" and "Extended streaming history" from the privacy page, then drop the zip they email you here.',
    link: { label: "Open the request page", url: "https://www.spotify.com/account/privacy/" },
    note: "The file is usually ready in a few days.",
  },
  {
    id: "apple",
    name: "Apple Music",
    how: "In the Music app choose File > Library > Export Library, then drop the XML file here.",
  },
  {
    id: "youtube",
    name: "YouTube Music",
    how: "Export your YouTube Music library and playlists from Google Takeout, unzip it, then drop the CSV files here one at a time.",
    link: { label: "Open Google Takeout", url: "https://takeout.google.com/" },
  },
  {
    id: "lastfm",
    name: "Last.fm",
    how: "Export your loved tracks to a CSV with a free Last.fm export tool, then drop the CSV here.",
  },
  {
    id: "lists",
    name: "Any CSV or M3U",
    how: "Any list with artist and title columns, from a transfer tool (TuneMyMusic, Soundiiz) or a player. Drop it here.",
  },
];

/** Where the user makes the developer app that connects their account. */
export const CONNECT_PAGE = "https://developer.spotify.com/dashboard/create";

/** Pages bringing music over may open in the browser. */
export const BRING_LINKS = [...BRING_CHOICES.flatMap((c) => (c.link ? [c.link.url] : [])), CONNECT_PAGE];

/** Store search links on the Missing list, by the key the core gives them. */
export const STORE_LINKS = [
  { key: "bandcamp", name: "Bandcamp" },
  { key: "qobuz", name: "Qobuz" },
  { key: "itunes", name: "iTunes" },
] as const;

/** Percent-encodes every byte but letters and digits, as the core does for store links. */
function encodeAll(s: string): string {
  return Array.from(new TextEncoder().encode(s), (b) =>
    (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) ? String.fromCharCode(b) : `%${b.toString(16).toUpperCase().padStart(2, "0")}`,
  ).join("");
}

/** Store search pages for a song, the same links the Missing list gets from the core. */
export function storeLinks(artist: string, title: string): Record<(typeof STORE_LINKS)[number]["key"], string> {
  const q = encodeAll(`${artist} ${title}`);
  return {
    bandcamp: `https://bandcamp.com/search?q=${q}&item_type=t`,
    qobuz: `https://www.qobuz.com/search?q=${q}`,
    itunes: `https://music.apple.com/search?term=${q}`,
  };
}

/** The connect card's words for the account source. */
export const ACCOUNT_TEXT = {
  service: "Spotify",
  brings: "Your liked songs, saved albums, playlists and followed artists, right away, with exact song codes for matching.",
  cant: "Your listening history and other people's playlists can't come this way. Those come from the account data zip.",
  needs: "It needs Spotify Premium and takes about two minutes, once.",
  noPlan: "No Premium? The account data zip brings the same music in a few days.",
  zip: { label: "Ask for the zip instead", url: "https://www.spotify.com/account/privacy/" },
  /** What the create-app form asks for, in its order. */
  form: [
    { label: "App name", value: "Platter" },
    { label: "App description", value: "Keeps my music player in step with my account" },
  ],
} as const;

export function importSourceName(id: string): string {
  return IMPORT_SOURCES.find((s) => s.id === id)?.name ?? id;
}

/**
 * Hosts whose music links Search reads when pasted (the core reads the same
 * list and does the lookup).
 */
export const MUSIC_LINK_HOSTS: readonly string[] = [
  "open.spotify.com",
  "play.spotify.com",
  "spotify.link",
  "music.apple.com",
  "geo.music.apple.com",
  "itunes.apple.com",
  "music.youtube.com",
  "youtube.com",
  "m.youtube.com",
  "youtu.be",
  "tidal.com",
  "listen.tidal.com",
  "deezer.com",
  "deezer.page.link",
  "link.deezer.com",
  "soundcloud.com",
  "on.soundcloud.com",
  "music.amazon.com",
  "music.amazon.co.uk",
  "music.amazon.de",
  "music.amazon.ca",
  "song.link",
  "album.link",
  "artist.link",
  "odesli.co",
];
