/**
 * Music links from other apps pasted into Search: the core says what one
 * points at, and Search looks for that instead of the link. The last link
 * read is kept so Search can say where its words came from.
 */
import { useEffect, useRef, useState } from "react";
import { create } from "zustand";
import { backend } from "../lib/backend";
import { MUSIC_LINK_HOSTS } from "../lib/importStrings";
import type { LinkFind } from "../lib/types";
import { useSettings } from "./settings";

/** Whether `text` is a link from one of the music services Search reads. */
export function isMusicLink(text: string): boolean {
  const t = text.trim();
  if (!t || t.length > 600 || /\s/.test(t)) return false;
  let url: URL;
  try {
    url = new URL(/^https?:\/\//i.test(t) ? t : `https://${t}`);
  } catch {
    return false;
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") return false;
  const host = url.hostname.toLowerCase().replace(/^www\./, "");
  if (!MUSIC_LINK_HOSTS.includes(host)) return false;
  return url.pathname.replace(/\/+/g, "") !== "" || url.search !== "";
}

interface LinkState {
  /** The last link read and what it pointed at. */
  from: LinkFind | null;
}

export const useMusicLinks = create<LinkState>(() => ({ from: null }));

/** "From the link: Lucid Dreams by Juice WRLD". */
export function fromLinkText(f: LinkFind): string {
  const what = f.kind === "artist" ? f.title : f.artist ? `${f.title} by ${f.artist}` : f.title;
  return `From the link: ${what}`;
}

export const LINK_LOOKING = "Looking up that link…";
export const LINK_FAILED = "Couldn't tell what that link is. Try typing the song's name instead.";

export interface LinkSearch {
  /** The text is a link (Search waits instead of searching for it). */
  isLink: boolean;
  looking: boolean;
  failed: boolean;
  /** What the words in the box came from, while they're still those words. */
  from: LinkFind | null;
}

/**
 * Watches a search box's text: a pasted music link is looked up and the box
 * gets what it points at (`replace`). Off in Settings, a link is searched as
 * typed.
 */
export function useLinkSearch(text: string, replace: (query: string) => void): LinkSearch {
  const on = useSettings((s) => s.settings?.musicLinks !== false);
  const link = on && isMusicLink(text) ? text.trim() : null;
  const [failedFor, setFailedFor] = useState<string | null>(null);
  const replaceRef = useRef(replace);
  replaceRef.current = replace;
  useEffect(() => {
    if (!link) return;
    let alive = true;
    setFailedFor(null);
    backend.musicLinkFind(link).then(
      (f) => {
        if (!alive) return;
        useMusicLinks.setState({ from: f });
        replaceRef.current(f.query);
      },
      () => alive && setFailedFor(link),
    );
    return () => {
      alive = false;
    };
  }, [link]);
  const from = useMusicLinks((s) => (s.from && s.from.query === text.trim() ? s.from : null));
  return { isLink: !!link, looking: !!link && failedFor !== link, failed: !!link && failedFor === link, from };
}
