/**
 * Home in the shelf look: the record you were in the middle of, on the
 * platter (its sleeve with the record half out, a catalogue line and a
 * way back in), then your shelf: what you play most lately as spines in
 * their covers' colours, with Liked Songs first. A long record has a thicker
 * spine, a record played a lot a worn one, and an album's year is printed at
 * its foot. A spine opens what it is.
 */
import { Heart } from "lucide-react";
import { useId, type CSSProperties } from "react";
import { Art } from "../../components/Art";
import { RecordDisc } from "../../components/Record";
import { headerColorsFromServer } from "../../lib/color";
import { releaseTypeLabel } from "../../lib/format";
import type { HomeItem, RecordProgress } from "../../lib/types";
import { useContextState } from "../../pages/cards";
import { seeded } from "../../shell/recordGeometry";
import { player } from "../../stores/player";
import { nav, type Route } from "../../stores/router";
import { sleeveTint } from "../NowPlaying";
import { mixIsDark } from "../statusBar";
import { itemInfo } from "./common";

/** The record's own colour: the server's tint, else its printed sleeve's tone. */
export function recordColour(tint: string | null | undefined, title: string): string {
  return headerColorsFromServer(tint)?.vivid ?? sleeveTint(title);
}

/** "Album · 2010 · Song 3 of 12": what the record is and where you left it. */
export function platterLine(p: RecordProgress): string {
  return [releaseTypeLabel(p.album), p.album.year ? String(p.album.year) : null, `Song ${p.nextNumber} of ${p.total}`].filter(Boolean).join(" · ");
}

export function OnThePlatter({ progress: p }: { progress: RecordProgress }) {
  const id = useId();
  const { isContext, playing } = useContextState("album", p.album.id);
  const open = () => nav.go({ name: "album", id: p.album.id });
  const resume = () => void (isContext ? player.toggle() : player.playAlbum(p.album.id, p.nextTrackId));
  return (
    <section className="ph-platter" aria-labelledby={id} data-testid="on-the-platter">
      <p className="ph-catline ph-platter__eyebrow">{isContext ? "On the platter" : "Left on the platter"}</p>
      <button type="button" className="ph-platter__sleeve" onClick={open} aria-label={`Open ${p.album.title}`}>
        <span className="ph-platter__disc" aria-hidden="true">
          <RecordDisc label={{ color: recordColour(p.album.tint, p.album.title) }} seed={p.album.id} sheen={false} />
        </span>
        <span className="ph-platter__cover">
          <Art path={p.album.thumb} fluid requestSize={320} tint={p.album.tint} sleeve={{ title: p.album.title, artist: p.album.artistTitle }} />
        </span>
      </button>
      <h2 className="ph-platter__title" id={id}>
        {p.album.title}
      </h2>
      <button type="button" className="ph-platter__artist" onClick={() => nav.go({ name: "artist", id: p.album.artistId })}>
        {p.album.artistTitle}
      </button>
      <p className="ph-catline ph-platter__line tabular">{platterLine(p)}</p>
      <div className="ph-platter__actions">
        <button type="button" className="ph-pill is-primary" onClick={resume}>
          {playing ? "Pause" : isContext ? "Play" : "Pick up where you left"}
        </button>
        <button type="button" className="ph-pill" onClick={open}>
          Open album
        </button>
      </div>
    </section>
  );
}

interface Spine {
  key: string;
  title: string;
  sub: string;
  colour: string;
  route: Route;
  liked?: boolean;
  /** Printed at the foot of an album's spine. */
  year?: number | null;
  /** Songs on it: a long record has a thicker spine. */
  songs: number;
  /** Plays: a record played a lot has a worn spine. */
  plays: number;
}

/** A spine's width in px: thicker the more songs, never under a finger's width. */
export function spineWidth(songs: number): number {
  return Math.round(Math.min(56, Math.max(44, 38 + songs)));
}

/** How worn a spine looks, 0 to 1, from its plays. */
export function spineWear(plays: number): number {
  return Math.round(Math.min(1, Math.max(0, plays) / 60) * 100) / 100;
}

/** A spine's height in px, from its key: a shelf of records is never quite even. */
export function spineHeight(key: string): number {
  return 140 + Math.round(seeded(key)() * 24);
}

export function spinesOf(items: HomeItem[], liked: boolean): Spine[] {
  const out: Spine[] = liked ? [{ key: "liked", title: "Liked Songs", sub: "", colour: "#e9e3d6", route: { name: "liked" }, liked: true, songs: 0, plays: 0 }] : [];
  for (const i of items) {
    const info = itemInfo(i);
    const songs = i.kind === "album" ? i.album.trackCount : i.kind === "playlist" ? i.playlist.trackCount : 10;
    const plays = i.kind === "album" ? i.album.viewCount : i.kind === "artist" ? i.artist.viewCount : 0;
    const year = i.kind === "album" ? i.album.year : null;
    out.push({ key: info.key, title: info.title, sub: info.sub, colour: recordColour(info.tint, info.title), route: info.route, songs, plays, year });
  }
  return out;
}

export function ShelfSpines({ items, liked, playingKey }: { items: HomeItem[]; liked: boolean; playingKey: string | null }) {
  const spines = spinesOf(items, liked);
  if (!spines.length) return null;
  return (
    <section className="ph-spines" aria-label="Your shelf">
      <h2 className="ph-catline ph-spines__head">Your shelf · played lately</h2>
      <ul className="ph-spines__row">
        {spines.map((s) => {
          const dark = mixIsDark(s.colour, 1);
          return (
            <li key={s.key}>
              <button
                type="button"
                className={`ph-spine ${playingKey === s.key ? "is-out" : ""}`}
                style={
                  {
                    height: spineHeight(s.key),
                    width: spineWidth(s.songs),
                    "--spine": s.colour,
                    "--wear": spineWear(s.plays),
                    color: dark ? "#f6f1e7" : "#1c1713",
                  } as CSSProperties
                }
                aria-label={s.sub ? `${s.title}, ${s.sub}` : s.title}
                onClick={() => nav.go(s.route)}
              >
                <span className="ph-spine__title">{s.title}</span>
                {s.liked ? (
                  <Heart size={12} fill="currentColor" aria-hidden="true" className="ph-spine__mark" />
                ) : s.year ? (
                  <span className="ph-spine__year tabular" aria-hidden="true">
                    {String(s.year).slice(-2).padStart(3, "’")}
                  </span>
                ) : (
                  <span className="ph-spine__hole" aria-hidden="true" />
                )}
              </button>
            </li>
          );
        })}
      </ul>
      <div className="ph-spines__ledge" aria-hidden="true" />
    </section>
  );
}
