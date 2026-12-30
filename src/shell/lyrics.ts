/**
 * Lyrics data and timing rules for the expanded view's lyrics mode,
 * kept apart from the components so they can be tested on their own: the
 * fetch (with a small cache), which line and word are current, the
 * auto-follow pause, and auto-show.
 */
import { useEffect, useState } from "react";
import { create } from "zustand";
import { backend } from "../lib/backend";
import type { LyricLine, LyricWord, Lyrics, LyricsCheckStatus } from "../lib/types";
import { isOffline } from "../lib/offline";
import { useApp } from "../stores/app";
import { useLyricsEditor } from "../stores/lyricsEditor";
import { usePlayer } from "../stores/player";
import { fullWindow, useFullWindow } from "../stores/fullWindow";
import { useSettings } from "../stores/settings";
import { useUi } from "../stores/ui";

// ---------------------------------------------------------------- fetch

/** Lyrics for the last few tracks (null: none), so skipping back doesn't refetch. */
const CACHE_SIZE = 30;
const cache = new Map<string, Lyrics | null>();
const pending = new Map<string, Promise<Lyrics | null>>();
/** Songs whose last lookup couldn't ask a source: never cached, asked again when back online. */
const failed = new Set<string>();
/** Moves on each clear, so a fetch from before it can't put stale lyrics back. */
let generation = 0;

export function clearLyricsCache() {
  generation++;
  cache.clear();
  pending.clear();
  failed.clear();
}

/**
 * Lyrics were looked up for the song this session (shown, held back,
 * checked, or the lookup couldn't ask): its menu offers "Wrong lyrics?".
 */
export function lyricsSeen(trackId: string): boolean {
  return !!cache.get(trackId) || failed.has(trackId);
}

/** What a lookup that failed outright reads as. */
const UNAVAILABLE: Lyrics = { synced: false, lines: [], notice: "unavailable" };

/** The core couldn't ask a source and found nothing else: not "no lyrics". */
export function isUnavailable(l: Lyrics | null | undefined): boolean {
  return l?.notice === "unavailable";
}

/** Ask again for every song whose lookup couldn't reach a source (back online). */
export function retryUnavailable() {
  for (const id of [...failed]) lyricsChanged(id);
}

/** Lyrics with words to show (not just a notice saying why there are none). */
export function hasWords(l: Lyrics | null | undefined): boolean {
  return !!l && !l.notice && !!(l.lines.length || l.timed?.length);
}

/** The track's lyrics, from the cache or the core: null when there are none to show. */
export function loadLyrics(trackId: string): Promise<Lyrics | null> {
  return loadLyricsInfo(trackId).then((l) => (hasWords(l) ? l : null));
}

/**
 * The core's whole answer, notices included ("Lyrics from the released
 * version", "Couldn't get lyrics"). A lookup that couldn't ask a source
 * (the "unavailable" notice, or the call itself failing) is never cached:
 * the next ask, Retry or coming back online asks again.
 */
export function loadLyricsInfo(trackId: string): Promise<Lyrics | null> {
  if (cache.has(trackId)) return Promise.resolve(cache.get(trackId) ?? null);
  let p = pending.get(trackId);
  if (!p) {
    const gen = generation;
    const current = () => gen === generation && pending.get(trackId) === p;
    const settle = () => {
      if (current()) pending.delete(trackId);
    };
    p = backend.lyrics(trackId).then(
      (l) => {
        const v = l && (hasWords(l) || l.notice) ? l : null;
        // Cleared or asked again while asking (a setting, an edit, a check
        // or a nudge changed): don't cache the old answer over the new one.
        if (current()) {
          if (isUnavailable(v)) {
            failed.add(trackId);
          } else {
            failed.delete(trackId);
            cache.set(trackId, v);
            if (cache.size > CACHE_SIZE) cache.delete(cache.keys().next().value!);
          }
        }
        settle();
        return v;
      },
      () => {
        if (current()) failed.add(trackId);
        settle();
        return UNAVAILABLE;
      },
    );
    pending.set(trackId, p);
  }
  return p;
}

/**
 * Lyrics for a track; `loading` until known. Turning LRCLIB on or off,
 * preferring your own lyrics, borrowed timing on live versions, and saving
 * lyrics in the editor ask again.
 */
export function useLyrics(trackId: string | null | undefined): {
  lyrics: Lyrics | null;
  loading: boolean;
  /** The whole answer: with a notice when nothing is shown and why. */
  info: Lyrics | null;
} {
  const lrclib = useSettings((s) => s.settings?.lyricsLrclib ?? false);
  const preferOwn = useSettings((s) => s.settings?.lyricsPreferOwn ?? false);
  const showAuto = useSettings((s) => s.settings?.showAutoLyrics ?? true);
  const liveTiming = useSettings((s) => s.settings?.lyricsLiveTiming ?? false);
  const version = useLyricsEditor((s) => s.version);
  const trust = useLyricsTrust((s) => s.version);
  const sources = `${lrclib}|${preferOwn}|${showAuto}|${liveTiming}|${version}|${trust}`;
  const [state, setState] = useState<{ key: string | null; trackId: string | null; lyrics: Lyrics | null; loading: boolean }>(
    () => ({ key: null, trackId: null, lyrics: null, loading: !!trackId }),
  );
  const key = trackId ? `${trackId}|${sources}` : null;
  if (key !== state.key) {
    const id = trackId ?? null;
    if (id && cache.has(id)) setState({ key, trackId: id, lyrics: cache.get(id) ?? null, loading: false });
    // The same song asked again (a check landed, a nudge, a pick): keep
    // showing what's there until the new answer arrives, so the view never
    // blanks or remounts. Only a different song shows the skeleton.
    else if (id && id === state.trackId && !state.loading) setState({ ...state, key });
    else setState({ key, trackId: id, lyrics: null, loading: !!id });
  }
  useEffect(() => {
    if (!trackId) return;
    let alive = true;
    loadLyricsInfo(trackId).then((lyrics) => alive && setState({ key: `${trackId}|${sources}`, trackId, lyrics, loading: false }));
    return () => {
      alive = false;
    };
  }, [trackId, sources]);
  return { lyrics: hasWords(state.lyrics) ? state.lyrics : null, loading: state.loading, info: state.lyrics };
}

/**
 * A notice the lyrics view can act on (not "you chose none" or "it's an
 * instrumental"): the lyrics button stays on. "Couldn't get lyrics" is one,
 * so a source being down never dims the button like a song with none.
 */
export function actionableNotice(l: Lyrics | null | undefined): boolean {
  return !!l?.notice && l.notice !== "chosenNone" && l.notice !== "instrumental";
}

/**
 * Lyrics checked against the song, a pick or an offset changed: `version`
 * moves so the views ask again.
 */
export const useLyricsTrust = create<{ version: number; checks: Record<string, LyricsCheckStatus> }>()(() => ({ version: 0, checks: {} }));

/** A song's check moved on. */
export function setCheckStatus(s: LyricsCheckStatus) {
  useLyricsTrust.setState((st) => ({ checks: { ...st.checks, [s.trackId]: s } }));
}

/** Ask the core where a song's check is (the view opened mid-check). */
export async function loadCheckStatus(trackId: string): Promise<void> {
  try {
    const s = await backend.lyricsCheckStatus(trackId);
    if (s && !useLyricsTrust.getState().checks[trackId]) setCheckStatus(s);
  } catch {
    // Nothing known: the plain checking note shows.
  }
}

/** "Try again" after a check couldn't run: forget its status and ask for the lyrics again (which asks for a check). */
export function retryCheck(trackId: string) {
  useLyricsTrust.setState((st) => {
    const checks = { ...st.checks };
    delete checks[trackId];
    return { checks };
  });
  lyricsChanged(trackId);
}

/** Forget a song's lyrics (or every song's) and ask again. */
export function lyricsChanged(trackId?: string) {
  if (trackId) {
    cache.delete(trackId);
    pending.delete(trackId);
  } else {
    clearLyricsCache();
  }
  useLyricsTrust.setState((s) => ({ version: s.version + 1 }));
}

// Back online (the browser says so, or the core reaches the server again):
// lookups that couldn't ask a source ask again.
if (typeof window !== "undefined") window.addEventListener("online", () => retryUnavailable());
useApp.subscribe((s, p) => {
  if (isOffline(p.health) && !isOffline(s.health)) retryUnavailable();
});

// ---------------------------------------------------------------- asked of the Bridge

/** How long "Writing down the words" shows after an ask (the core's WRITING_S). */
export const WRITING_MS = 10 * 60_000;

/** Songs the Bridge was asked to write down (this device can't): when, this session. */
export const useLyricsAsked = create<{ at: Record<string, number> }>(() => ({ at: {} }));

/** The core asked the Bridge for these songs. */
export function noteLyricsAsked(ids: string[], now = Date.now()) {
  useLyricsAsked.setState((s) => {
    const at = { ...s.at };
    for (const id of ids) at[id] = now;
    return { at };
  });
}

/**
 * This song's lyrics are being written down at home (a computer or the Bridge): asked within the last ten
 * minutes. Asks the core once for a song it hasn't heard about (an ask sent
 * before this view opened), and turns false when the ten minutes are up.
 */
export function useLyricsComing(trackId: string | null | undefined): boolean {
  const at = useLyricsAsked((s) => (trackId ? s.at[trackId] : undefined));
  const known = at !== undefined;
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!trackId || known) return;
    let alive = true;
    backend.lyricsAsked(trackId).then(
      (yes) => {
        if (alive && yes) noteLyricsAsked([trackId]);
      },
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [trackId, known]);
  useEffect(() => {
    if (at === undefined) return;
    const left = at + WRITING_MS - Date.now();
    if (left <= 0) return;
    const t = setTimeout(() => setTick((n) => n + 1), left + 20);
    return () => clearTimeout(t);
  }, [at]);
  return at !== undefined && Date.now() - at < WRITING_MS;
}

let trustStarted = false;

/** Follow the core's lyrics events (once, at startup). */
export async function startLyricsTrust(): Promise<void> {
  if (trustStarted) return;
  trustStarted = true;
  await backend.listen("lyrics://checked", ({ trackId }) => lyricsChanged(trackId));
  await backend.listen("lyrics://check-status", (s) => setCheckStatus(s));
  await backend.listen("lyrics://choices", () => lyricsChanged());
  await backend.listen("lyrics://asked", (ids) => noteLyricsAsked(ids));
}

// Checking against the song, fixing its timing and released lyrics for other
// versions change what shows.
useSettings.subscribe((s, p) => {
  const k = (x: typeof s) => `${x.settings?.lyricsCheckAudio}|${x.settings?.lyricsFixTiming}|${x.settings?.lyricsReleasedForVersions}`;
  if (s.settings && p.settings && k(s) !== k(p)) lyricsChanged();
});

// Turning LRCLIB on finds lyrics Plex didn't have; off drops them. Preferring
// your own lyrics changes which source wins.
let lastSources: string | undefined;
useSettings.subscribe((s) => {
  if (!s.settings) return;
  const v = `${s.settings.lyricsLrclib}|${s.settings.lyricsPreferOwn}|${s.settings.showAutoLyrics}|${s.settings.lyricsLiveTiming}`;
  if (lastSources !== undefined && v !== lastSources) clearLyricsCache();
  lastSources = v;
});
// Saving or removing lyrics in the editor.
useLyricsEditor.subscribe((s, p) => s.version !== p.version && clearLyricsCache());

// ---------------------------------------------------------------- timing

/** The timed lines to show, or null when the lyrics aren't synced. */
export function timedLines(l: Lyrics | null | undefined): LyricLine[] | null {
  return l?.synced && l.timed?.length ? l.timed : null;
}

/** Index of the line playing at `ms` (the last one started), -1 before the first. */
export function currentLineIndex(lines: { startMs: number }[], ms: number): number {
  let lo = 0;
  let hi = lines.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (lines[mid].startMs <= ms) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return found;
}

/** Index of the word playing at `ms` in a line, -1 before its first word. */
export function currentWordIndex(words: LyricWord[] | undefined, ms: number): number {
  return words?.length ? currentLineIndex(words, ms) : -1;
}

/** Where a line stands against the current one. */
export function lineState(i: number, current: number): "past" | "current" | "future" {
  return i < current ? "past" : i === current ? "current" : "future";
}

/** Where the current line sits in the view: a little above the middle. */
export const FOLLOW_ANCHOR = 0.42;

/** Scroll offset that puts a line at the anchor, clamped to the scroll range. */
export function followTarget(lineTop: number, lineHeight: number, viewHeight: number, scrollHeight: number): number {
  const top = lineTop + lineHeight / 2 - viewHeight * FOLLOW_ANCHOR;
  return Math.max(0, Math.min(top, Math.max(0, scrollHeight - viewHeight)));
}

/**
 * Playback position between the core's updates (4 a second): the last
 * update plus the time since, while playing. Word timing needs better than
 * 250 ms.
 */
export function interpolate(base: { positionMs: number; at: number }, now: number, playing: boolean, durationMs: number): number {
  const ms = playing ? base.positionMs + Math.max(0, now - base.at) : base.positionMs;
  return durationMs > 0 ? Math.min(ms, durationMs) : ms;
}

/** A position this far from where playback should be is a seek, not a tick. */
export const SEEK_JUMP_MS = 1500;

/** The core's last position and when it came, shared by every lyrics view and Tap to sync. */
let head = { positionMs: usePlayer.getState().positionMs, at: performance.now() };
const seekListeners = new Set<() => void>();

usePlayer.subscribe((s, p) => {
  const now = performance.now();
  const wasPlaying = p.state?.status === "playing";
  if (s.positionMs !== p.positionMs) {
    const expected = interpolate(head, now, wasPlaying, p.durationMs);
    head = { positionMs: s.positionMs, at: now };
    if (Math.abs(s.positionMs - expected) > SEEK_JUMP_MS) seekListeners.forEach((f) => f());
  } else if (s.state?.status !== p.state?.status) {
    // Paused (or playing again) between ticks: carry on from where playback
    // got to, not from the last tick up to 250 ms back, so the highlight
    // never steps back to the line before.
    head = { positionMs: interpolate(head, now, wasPlaying, p.durationMs), at: now };
  }
});

/** Where playback is now, between the core's updates. */
export function currentPositionMs(now = performance.now()): number {
  const st = usePlayer.getState();
  return interpolate(head, now, st.state?.status === "playing", st.durationMs);
}

/** Playback is known to be at `ms` now (a line was clicked to seek there). */
export function setPlayhead(ms: number) {
  head = { positionMs: ms, at: performance.now() };
  headMoved.forEach((f) => f());
}

const headMoved = new Set<() => void>();

/** When the next line or word starts after `ms`; Infinity after the last. */
export function nextChangeMs(lines: LyricLine[], ms: number): number {
  const i = currentLineIndex(lines, ms);
  const words = i >= 0 ? lines[i].words : undefined;
  return Math.min(lines[i + 1]?.startMs ?? Infinity, words?.[currentWordIndex(words, ms) + 1]?.startMs ?? Infinity);
}

/**
 * Calls `measure` whenever another line or word may be playing: at the moment
 * the next one starts, and when the position or play state changes. Between
 * those nothing runs, so a phone showing lyrics (or only their card) isn't
 * kept busy every frame. `exact` false waits for the position updates alone.
 */
export function followPlayhead(lines: LyricLine[], measure: () => void, exact = true): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const run = () => {
    clearTimeout(timer);
    measure();
    if (!exact || usePlayer.getState().state?.status !== "playing") return;
    const ms = currentPositionMs();
    const wait = nextChangeMs(lines, ms) - ms;
    // Positions come four times a second and put this right, so a far-off line needs no timer.
    if (wait < 1000) timer = setTimeout(run, Math.max(1, Math.ceil(wait)));
  };
  const unsub = usePlayer.subscribe((s, p) => {
    if (s.positionMs !== p.positionMs || s.state?.status !== p.state?.status) run();
  });
  headMoved.add(run);
  run();
  return () => {
    unsub();
    headMoved.delete(run);
    clearTimeout(timer);
  };
}

/** Called on every seek (a jump in position, playing or paused). */
export function onSeek(f: () => void): () => void {
  seekListeners.add(f);
  return () => seekListeners.delete(f);
}

// ---------------------------------------------------------------- auto-show

const isPlaying = (s: string | undefined) => s === "playing" || s === "loading" || s === "buffering";

/**
 * "Lyrics: Auto-show when available": a new song with synced lyrics that
 * starts while the now-playing panel is open opens the expanded view in
 * lyrics mode. An expanded view that's already open keeps the mode the user
 * picked. The session restored at launch doesn't count, and Off never opens it.
 */
export function useLyricsAutoShow() {
  useEffect(
    () =>
      usePlayer.subscribe((s, prev) => {
        const id = s.state?.track?.id;
        if (!id || !prev.state || id === prev.state.track?.id || !isPlaying(s.state?.status)) return;
        if (useSettings.getState().settings?.lyricsMode !== "autoShow") return;
        if (!useUi.getState().nowPlayingOpen || useFullWindow.getState().open) return;
        void loadLyrics(id).then((l) => {
          // Still the same song, the panel still open, and the view not opened meanwhile.
          if (!timedLines(l) || usePlayer.getState().state?.track?.id !== id || !useUi.getState().nowPlayingOpen) return;
          if (useFullWindow.getState().open) return;
          fullWindow.open("lyrics");
        });
      }),
    [],
  );
}
