/**
 * The quiet parts of the lyrics view: the line under the lyrics (where they
 * came from, and one "Lyrics options" menu holding the timing nudge, "Wrong
 * lyrics?", editing, translating and sharing), the timing bar (−/+ 0.5 s,
 * the - and + keys, "Tap to sync"), the "Wrong lyrics?" picker, and what the
 * view says when nothing is shown (released lyrics held back, nothing
 * matched, none chosen). The check against the song runs without a word:
 * it only shows by moving the timing or swapping lyrics that don't match.
 */
import { AlertTriangle, AudioLines, Clock, Globe, Image as ImageIcon, Languages, Minus, MoreHorizontal, PenLine, Plus, X } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useState, type MouseEvent } from "react";
import { openContextMenu } from "../components/ContextMenu";
import { Button } from "../components/Button";
import { Dialog } from "../components/Dialog";
import { backend } from "../lib/backend";
import { formatDuration, trackArtistLine } from "../lib/format";
import { LYRIC_LINES_MAX } from "../lib/shareCard";
import type { LyricLine, Lyrics, LyricsCandidate, LyricsCandidates, LyricsCheck, LyricsVerdict, Track } from "../lib/types";
import { FIND_WORDS, findWordsOnline, openLyricsEditor, useLyricsEditor } from "../stores/lyricsEditor";
import { openShareCard, useLyricPick } from "../stores/shareCard";
import { useSettings, updateSettings } from "../stores/settings";
import { toast } from "../stores/toasts";
import type { MenuItem } from "../stores/ui";
import { transcribe } from "../stores/transcribe";
import {
  chooseLyrics,
  closeWrongLyrics,
  NUDGE_MS,
  nudgeLyricsOffset,
  offsetArrived,
  openWrongLyrics,
  setLyricsOffset,
  setTapping,
  useWrongLyrics,
} from "../stores/wrongLyrics";
import type { Extras } from "./lyricExtras";
import { currentPositionMs, lyricsChanged, retryCheck, useLyricsTrust } from "./lyrics";
import { SHARE_LABEL, useShareTranscription } from "./ShareTranscription";
import "./lyrics-trust.css";

/** How long the spinner shows before the note says the check is waiting. */
export const CHECK_WAIT_MS = 30_000;
/** How long without a result before the note offers Try again. */
export const CHECK_STUCK_MS = 120_000;

export type CheckPhase = LyricsCheck | "waiting" | "stuck";

/** When each song's check was first seen going (kept across views and reloads of its lyrics). */
const checkSince = new Map<string, number>();

/** Forget when checks started (tests). */
export function resetCheckClocks() {
  checkSince.clear();
}

/**
 * How long a check has gone on: still going after CHECK_WAIT_MS is
 * "waiting" (the spinner stops), after CHECK_STUCK_MS "stuck" (Try again,
 * when the core hasn't said where the check is). The clock starts when the
 * song's check is first seen going (or `retry` asks again) and stops with
 * any other status.
 */
export function useCheckPhase(trackId: string, check: LyricsCheck | undefined): { phase: CheckPhase | undefined; retry: () => void } {
  const [, setTick] = useState(0);
  const going = check === "checking";
  if (going && !checkSince.has(trackId)) checkSince.set(trackId, Date.now());
  const at = going ? checkSince.get(trackId)! : 0;
  useEffect(() => {
    if (!going) {
      checkSince.delete(trackId);
      return;
    }
    const timers = [CHECK_WAIT_MS, CHECK_STUCK_MS].map((ms) => {
      const left = at + ms - Date.now();
      return left > 0 ? setTimeout(() => setTick((n) => n + 1), left) : null;
    });
    return () => timers.forEach((t) => t && clearTimeout(t));
  }, [trackId, going, at]);
  const retry = useCallback(() => {
    checkSince.set(trackId, Date.now());
    setTick((n) => n + 1);
    retryCheck(trackId);
  }, [trackId]);
  if (!going) return { phase: check, retry };
  const took = Date.now() - at;
  return { phase: took >= CHECK_STUCK_MS ? "stuck" : took >= CHECK_WAIT_MS ? "waiting" : "checking", retry };
}

export const NOTICE_TEXT = {
  versionHeld: "Lyrics from the released version, may not match",
  checking: "Getting the lyrics…",
  noneMatched: "None of the lyrics found match this song",
  chosenNone: "You turned lyrics off for this song",
  unavailable: "Couldn't get lyrics right now",
  instrumental: "This song is instrumental",
} as const;

/** Under "Couldn't get lyrics right now". */
export const UNAVAILABLE_NOTE = "A lyrics source couldn't be reached. Platter asks again when you're back online.";

/** "+1.5 s", "−0.5 s". */
export function offsetText(ms: number): string {
  const s = (Math.abs(ms) / 1000).toFixed(1);
  return `${ms < 0 ? "−" : "+"}${s} s`;
}

/** The offset that makes `line` start where playback is now. */
export function tapOffset(line: Pick<LyricLine, "startMs">, positionMs: number, currentOffsetMs: number): number {
  return Math.round((currentOffsetMs + positionMs - line.startMs) / 100) * 100;
}

// ---------------------------------------------------------------- the toolbar

/** Said on the timing controls while the check may still move the timing itself. */
export const TIMING_HELD = "Timing can be moved once the check against the song finishes";

/**
 * The check against the song is still running and may move the timing
 * itself: a nudge now would be added on top of its correction, so the
 * stepper and Tap to sync wait. They come back if the check stalls.
 */
export function useTimingHeld(lyrics: Lyrics, trackId: string): boolean {
  const { phase } = useCheckPhase(trackId, lyrics.check);
  const failed = useLyricsTrust((s) => s.checks[trackId]?.state === "failed");
  return lyrics.check === "checking" && phase !== "stuck" && !failed;
}

/** −, the offset (click to reset) and +, in one control. The - and + keys nudge too. */
function TimingStepper({ lyrics, track, held }: { lyrics: Lyrics; track: Track; held: boolean }) {
  const fetched = lyrics.offsetMs ?? 0;
  // A press shows at once, before the lyrics come back with it.
  const offset = useWrongLyrics((s) => s.offsets[track.id] ?? fetched);
  useEffect(() => offsetArrived(track.id, fetched), [track.id, fetched]);
  return (
    <span className="lyrics-trust__stepper" role="group" aria-label="Lyrics timing" title={held ? TIMING_HELD : undefined}>
      <button
        type="button"
        className="lyrics-trust__step"
        aria-label="Show lyrics 0.5 seconds earlier"
        title={held ? TIMING_HELD : "Earlier (−)"}
        disabled={held}
        onClick={() => void nudgeLyricsOffset(track.id, fetched, -NUDGE_MS)}
      >
        <Minus size={14} aria-hidden="true" />
      </button>
      {offset !== 0 ? (
        <button
          type="button"
          className="lyrics-trust__offset is-moved"
          aria-label={`Timing moved ${offsetText(offset)}. Reset`}
          title="Reset the timing"
          disabled={held}
          onClick={() => void setLyricsOffset(track.id, 0)}
        >
          {offsetText(offset)}
        </button>
      ) : (
        <span className="lyrics-trust__offset" title="Timing as found">
          0 s
        </span>
      )}
      <button
        type="button"
        className="lyrics-trust__step"
        aria-label="Show lyrics 0.5 seconds later"
        title={held ? TIMING_HELD : "Later (+)"}
        disabled={held}
        onClick={() => void nudgeLyricsOffset(track.id, fetched, NUDGE_MS)}
      >
        <Plus size={14} aria-hidden="true" />
      </button>
    </span>
  );
}

/** While the timing bar is open, the - and + keys nudge the timing (not while typing, in a dialog or menu, or while the check may move it). */
function useNudgeKeys(trackId: string, fetched: number, on: boolean) {
  const pickerOpen = useWrongLyrics((s) => !!s.track);
  // Listening from the moment the stepper shows enabled, so a press right then isn't lost.
  useLayoutEffect(() => {
    if (!on) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || pickerOpen) return;
      const t = e.target as HTMLElement | null;
      if (t?.closest?.("input, textarea, select, [contenteditable=true], .dialog, [role=menu]")) return;
      const step = e.key === "-" || e.key === "_" ? -NUDGE_MS : e.key === "+" || e.key === "=" ? NUDGE_MS : 0;
      if (!step) return;
      e.preventDefault();
      // From what shows now, so a held key or quick presses all count.
      void nudgeLyricsOffset(trackId, fetched, step);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [trackId, fetched, pickerOpen, on]);
}

/** Under lyrics with lines that may be misheard. */
export const GUESS_NOTE = "Lines in italics are a best guess.";

/** Some lines shown were heard and aren't surely right. */
const hasGuesses = (l: Lyrics) => !!l.synced && !!l.timed?.some((t) => t.guess && t.text.trim());

/**
 * What to know about words that weren't all published for this song: Platter
 * wrote them down, or fitted another version's (null: nothing).
 */
export function heardNote(l: Lyrics): string | null {
  const how = l.source === "auto" ? "Written down by Platter" : l.pieced ? "Fitted to this version" : null;
  return how && hasGuesses(l) ? `${how}. ${GUESS_NOTE}` : how;
}

/** Where lyrics came from, in a few words (null: the credit line says it). */
export function lyricsFrom(l: Lyrics): string | null {
  const heard = heardNote(l);
  if (heard) return heard;
  switch (l.source) {
    case "user":
      return "Your lyrics";
    case "file":
      return l.pick === "file" ? "Saved in this song's file" : "From the lyrics file next to this song";
    case "lrclib":
      return l.credit ? null : "From LRCLIB";
    default:
      return l.credit ? null : "From your server";
  }
}

/** The menu button's name. */
export const OPTIONS_LABEL = "Lyrics options";
/** The menu item that opens the timing bar. */
export const TIMING_ITEM = "Timing is off";

export interface FooterProps {
  lyrics: Lyrics;
  track: Track;
  synced: boolean;
  /** The shown lines' text, for Share lyrics. */
  texts: string[];
  extras: Extras;
}

/**
 * One quiet row under the lyrics: where they came from on the left, and on
 * the right one "Lyrics options" button whose menu has Timing is off
 * (synced lyrics: opens the timing bar), Wrong lyrics?, Edit, Translate,
 * Share lyrics and, for a reviewed transcription, sharing it publicly.
 * While picking lines to share, the row is the pick bar.
 */
export function LyricsFooter({ lyrics, track, synced, texts, extras }: FooterProps) {
  const [timing, setTiming] = useState(false);
  const tapping = useWrongLyrics((s) => s.tapping === track.id);
  const held = useTimingHeld(lyrics, track.id);
  const fetched = lyrics.offsetMs ?? 0;
  const own = useLyricsEditor((s) => s.ownIds.has(track.id));
  const picking = useLyricPick((s) => s.picking && s.trackId === track.id);
  const share = useShareTranscription(lyrics, track);
  useNudgeKeys(track.id, fetched, timing && synced && !held);
  // A new song closes the timing bar and ends tapping.
  useEffect(
    () => () => {
      setTiming(false);
      setTapping(null);
    },
    [track.id],
  );
  // Lyrics without timing close the bar, so it doesn't come back by itself.
  useEffect(() => {
    if (!synced) setTiming(false);
  }, [synced]);
  // The check started meanwhile: tapping waits with the stepper.
  useEffect(() => {
    if (held && useWrongLyrics.getState().tapping === track.id) setTapping(null);
  }, [held, track.id]);
  const mine = lyrics.source === "user" || lyrics.source === "auto";
  const label = lyricsFrom(lyrics);

  const menu = (e: MouseEvent<HTMLButtonElement>) => {
    const items: MenuItem[] = [];
    if (synced) items.push({ label: TIMING_ITEM, icon: Clock, onSelect: () => setTiming(true) });
    items.push({ label: "Wrong lyrics?", icon: AlertTriangle, onSelect: () => openWrongLyrics(track) });
    items.push({ label: mine ? "Edit lyrics" : own ? "Edit your lyrics" : "Write your own", icon: PenLine, onSelect: () => openLyricsEditor(track) });
    if (extras.canTranslate)
      items.push({
        label: extras.trans ? "Hide translation" : "Translate",
        icon: Languages,
        disabled: extras.translating,
        onSelect: extras.toggleTranslation,
      });
    items.push({ label: "Share lyrics", icon: ImageIcon, separator: true, onSelect: () => useLyricPick.getState().start(track.id) });
    if (share.offer) items.push({ label: SHARE_LABEL, icon: Globe, onSelect: share.open });
    openContextMenu(OPTIONS_LABEL, items, e.currentTarget);
  };

  return (
    <div className="lyrics-trust" role="group" aria-label="Lyrics tools">
      {timing && synced && (
        <div className="lyrics-trust__timing" role="toolbar" aria-label="Lyrics timing tools">
          <TimingStepper lyrics={lyrics} track={track} held={held} />
          <button
            type="button"
            className={`lyrics-trust__btn ${tapping ? "is-on" : ""}`}
            aria-pressed={tapping}
            title={held ? TIMING_HELD : "Click a line as it's sung to line the lyrics up there"}
            disabled={held}
            onClick={() => setTapping(tapping ? null : track.id)}
          >
            Tap to sync
          </button>
          <button
            type="button"
            className="lyrics-trust__btn"
            onClick={() => {
              setTapping(null);
              setTiming(false);
            }}
          >
            Done
          </button>
          {tapping && (
            <span className="lyrics-trust__hint" role="status">
              Click a line as it's sung.
            </span>
          )}
        </div>
      )}
      {picking ? (
        <LyricPickBar track={track} texts={texts} />
      ) : (
        <div className="lyrics-trust__bar">
          <span className="lyrics-trust__from">{label}</span>
          {heardNote(lyrics) && (
            <button type="button" className="lyrics-trust__btn" onClick={() => void findWordsOnline(track)}>
              {FIND_WORDS}
            </button>
          )}
          <button type="button" className="lyrics-trust__btn lyrics-trust__more" aria-label={OPTIONS_LABEL} aria-haspopup="menu" title={OPTIONS_LABEL} onClick={menu}>
            <MoreHorizontal size={18} aria-hidden="true" />
          </button>
        </div>
      )}
      {share.dialog}
    </div>
  );
}

/** Share lyrics, while picking: how many lines are picked, Cancel and Share lyrics. */
function LyricPickBar({ track, texts }: { track: Track; texts: string[] }) {
  const pick = useLyricPick();
  // A new song, or leaving the view, ends picking.
  useEffect(() => () => useLyricPick.getState().cancel(), [track.id]);
  const n = pick.picked.length;
  return (
    <div className="lyrics__pickbar" role="group" aria-label="Pick lyrics to share">
      <span className="lyrics__pickcount" aria-live="polite">
        {n === 0 ? `Pick up to ${LYRIC_LINES_MAX} lines` : `${n} of ${LYRIC_LINES_MAX} lines`}
      </span>
      <Button variant="ghost" size="sm" onClick={pick.cancel}>
        Cancel
      </Button>
      <Button
        variant="primary"
        size="sm"
        disabled={n === 0}
        onClick={() => {
          const lines = pick.picked.map((i) => texts[i]).filter(Boolean);
          pick.cancel();
          openShareCard({
            kind: "track",
            id: track.id,
            title: track.title,
            subtitle: trackArtistLine(track),
            thumb: track.thumb,
            durationMs: track.durationMs,
            lyrics: lines,
          });
        }}
      >
        Share lyrics
      </Button>
    </div>
  );
}

/** A line clicked while tapping: set the offset so it starts now. True when it was used. */
export function tapLine(trackId: string, line: LyricLine, lyrics: Lyrics): boolean {
  if (useWrongLyrics.getState().tapping !== trackId) return false;
  // Where playback is this instant, not the last 4-a-second tick.
  const pos = currentPositionMs();
  // The line's time already carries the offset these lyrics came with.
  void setLyricsOffset(trackId, tapOffset(line, pos, lyrics.offsetMs ?? 0));
  setTapping(null);
  return true;
}

// ---------------------------------------------------------------- nothing shown

/** What the lyrics view says instead of lyrics, and what can be done. */
export function LyricsNotice({ info, track }: { info: Lyrics; track: Track }) {
  const n = info.notice;
  if (!n || n === "checking") return null;
  return (
    <div className="lyrics-page__empty-wrap lyrics-trust__notice">
      <p className="lyrics-page__empty">{NOTICE_TEXT[n]}</p>
      {n === "versionHeld" && (
        <p className="lyrics-trust__notice-note">
          This is another version of the song (unreleased, alternate, live or tagged with a version), so its words may differ.
        </p>
      )}
      {n === "unavailable" && <p className="lyrics-trust__notice-note">{UNAVAILABLE_NOTE}</p>}
      <div className="lyrics-trust__notice-actions">
        {n === "versionHeld" && info.pick && (
          <Button variant="primary" onClick={() => void chooseLyrics(track.id, info.pick!)}>
            Use anyway
          </Button>
        )}
        {n === "chosenNone" && (
          <Button variant="primary" onClick={() => void chooseLyrics(track.id, null)}>
            Show lyrics again
          </Button>
        )}
        {n === "unavailable" && (
          <Button variant="primary" onClick={() => lyricsChanged(track.id)}>
            Retry
          </Button>
        )}
        {n !== "noneMatched" && (
          <Button variant="ghost" onClick={() => openWrongLyrics(track)}>
            Wrong lyrics?
          </Button>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- the picker

const SOURCE_TEXT: Record<LyricsCandidate["origin"], string> = {
  user: "Your lyrics",
  server: "From your server",
  lrclibExact: "LRCLIB",
  lrclibSearch: "LRCLIB, found by title",
  auto: "Transcribed on this computer",
};

export const VERDICT_TEXT: Record<LyricsVerdict, string> = {
  match: "Matches the song",
  matchOffset: "Matches the song, timing moved",
  noMatch: "Doesn't match the song",
  cantTell: "Couldn't tell",
};

function sourceText(c: LyricsCandidate): string {
  if (c.key === "file") return "Saved in the song's file";
  if (c.origin === "server" && c.source === "file") return "Lyrics file next to the song";
  return SOURCE_TEXT[c.origin];
}

function CandidateRow({ c, selected, onPick }: { c: LyricsCandidate; selected: boolean; onPick: () => void }) {
  const meta = [sourceText(c), c.album, c.durationMs ? formatDuration(c.durationMs) : null, c.synced ? "Synced" : "Not synced"].filter(
    Boolean,
  );
  const verdict = c.check ? VERDICT_TEXT[c.check] : c.origin === "user" || c.origin === "auto" ? null : "Not checked";
  return (
    <li>
      <button
        type="button"
        role="radio"
        aria-checked={selected}
        className={`wrong-lyrics__row ${selected ? "is-selected" : ""}`}
        onClick={onPick}
      >
        <span className="wrong-lyrics__radio" aria-hidden="true" />
        <span className="wrong-lyrics__body">
          <span className="wrong-lyrics__preview">{c.preview[0] ?? "(no words)"}</span>
          {c.preview[1] && <span className="wrong-lyrics__preview2">{c.preview[1]}</span>}
          <span className="wrong-lyrics__meta">{meta.join(" · ")}</span>
          <span className="wrong-lyrics__tags">
            {verdict && <span className={`wrong-lyrics__tag is-${c.check ?? "unchecked"}`}>{verdict}</span>}
            {c.otherVersion && <span className="wrong-lyrics__tag">Released version</span>}
          </span>
        </span>
      </button>
    </li>
  );
}

/** "Wrong lyrics?": every set found, transcribe, write or paste, or none. */
export function WrongLyricsDialog() {
  const track = useWrongLyrics((s) => s.track);
  const trust = useLyricsTrust((s) => s.version);
  const transcribeOn = useSettings((s) => s.settings?.transcribeLyrics ?? false);
  const [list, setList] = useState<{ id: string; c: LyricsCandidates } | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!track) return;
    let alive = true;
    setFailed(false);
    backend.lyricsCandidates(track.id).then(
      (c) => alive && setList({ id: track.id, c }),
      () => alive && setFailed(true),
    );
    return () => {
      alive = false;
    };
  }, [track, trust]);
  if (!track) return null;
  const c = list?.id === track.id ? list.c : null;
  const shown = c?.items.find((i) => i.shown)?.key;
  const selected = c?.pick ?? shown;
  const pick = async (key: string | null, msg?: string) => {
    if (await chooseLyrics(track.id, key)) {
      closeWrongLyrics();
      if (msg) toast.info(msg);
    }
  };
  const lookAgain = async () => {
    try {
      await backend.lyricsLookAgain(track.id);
      setList(null);
      // Asks for the lyrics and the list again.
      lyricsChanged(track.id);
    } catch {
      toast.error("Couldn't look for lyrics again");
    }
  };
  const transcribeNow = async () => {
    if (!transcribeOn) await updateSettings({ transcribeLyrics: true });
    // Picked first, so the song is transcribed even when official lyrics
    // match. With nothing found there's nothing to turn down, and the real
    // words should still show once somebody shares them.
    if (!c || c.items.some((i) => i.origin !== "auto")) await chooseLyrics(track.id, "auto");
    await transcribe.track(track.id);
    closeWrongLyrics();
  };
  return (
    <Dialog open onClose={closeWrongLyrics} label="Wrong lyrics?" className="wrong-lyrics">
      <header className="wrong-lyrics__head">
        <h2 className="wrong-lyrics__title">Wrong lyrics?</h2>
        <p className="wrong-lyrics__song truncate">
          {track.title} · {trackArtistLine(track)}
        </p>
      </header>
      {failed && <p className="wrong-lyrics__empty">The lyrics found couldn't be listed. Try again.</p>}
      {!c && !failed && <p className="wrong-lyrics__empty">Looking for lyrics…</p>}
      {c && (
        <>
          {c.items.length ? (
            <ul className="wrong-lyrics__list" role="radiogroup" aria-label="Lyrics found for this song">
              {c.items.map((i) => (
                <CandidateRow key={i.key} c={i} selected={selected === i.key} onPick={() => void pick(i.key)} />
              ))}
            </ul>
          ) : (
            <p className="wrong-lyrics__empty">No lyrics were found for this song.</p>
          )}
          {c.pick && (
            <button type="button" className="lyrics__source-edit wrong-lyrics__auto" onClick={() => void pick(null, "Platter picks the lyrics again.")}>
              Let Platter pick
            </button>
          )}
          <button
            type="button"
            className="lyrics__source-edit wrong-lyrics__auto"
            title="Ask the lyrics sources again, in case they have this song now"
            onClick={() => void lookAgain()}
          >
            Look again
          </button>
        </>
      )}
      <div className="wrong-lyrics__actions">
        <Button variant="ghost" icon={<AudioLines size={16} />} onClick={() => void transcribeNow()}>
          Transcribe this song
        </Button>
        <Button
          variant="ghost"
          icon={<PenLine size={16} />}
          onClick={() => {
            closeWrongLyrics();
            openLyricsEditor(track);
          }}
        >
          Write or paste lyrics
        </Button>
        <Button
          variant="ghost"
          icon={<X size={16} />}
          disabled={c?.pick === "none"}
          onClick={() => void pick("none", "Lyrics are off for this song.")}
        >
          No lyrics for this song
        </Button>
      </div>
      <div className="wrong-lyrics__foot">
        <Button variant="secondary" onClick={closeWrongLyrics}>
          Close
        </Button>
      </div>
    </Dialog>
  );
}

/** Settings: how many songs have a lyrics choice, and Reset. */
export function LyricsChoicesControl({ labelledBy }: { labelledBy?: string }) {
  const [n, setN] = useState<number | null>(null);
  useEffect(() => {
    let alive = true;
    backend.lyricsChoicesCount().then(
      (v) => alive && setN(v),
      () => alive && setN(0),
    );
    return () => {
      alive = false;
    };
  }, []);
  const reset = async () => {
    try {
      const was = await backend.lyricsChoicesClear();
      setN(0);
      lyricsChanged();
      toast.info(was === 1 ? "Lyrics choices reset for 1 song" : `Lyrics choices reset for ${was} songs`);
    } catch {
      toast.error("Couldn't reset the lyrics choices");
    }
  };
  return (
    <span className="lyrics-trust__choices" aria-labelledby={labelledBy}>
      <span className="lyrics-trust__count">{n === null ? "" : n === 1 ? "1 song" : `${n} songs`}</span>
      <Button size="sm" disabled={!n} aria-label="Reset lyrics choices" onClick={() => void reset()}>
        Reset
      </Button>
    </span>
  );
}
