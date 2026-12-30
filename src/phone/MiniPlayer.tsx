/**
 * The floating mini player above the tabs: tinted from the cover, the song
 * over its artist, the output button and play or
 * pause, and a thin progress line along the bottom edge (paused too).
 * Tapping it opens now playing, and so does a swipe up; a swipe sideways
 * changes the song.
 */
import { Pause, Play, X } from "lucide-react";
import type { CSSProperties } from "react";
import { Art } from "../components/Art";
import type { Tap } from "../lib/types";
import { trackArtistLine } from "../lib/format";
import { usePlaybackNote } from "../lib/playbackNote";
import { useArtColours } from "../lib/useTint";
import { player, usePlayer } from "../stores/player";
import { ProgressLine, tap } from "./bits";
import { OutputButton } from "./DeviceSheet";
import { phone } from "./phoneUi";
import { GettingLine } from "../components/GettingLine";
import { dismissTap, followTaps, getting, gettingLabel, stuck, useTaps } from "../stores/taps";
import { useEffect, useRef } from "react";
import { useMiniSwipe } from "./miniSwipe";

export function MiniPlayer() {
  const track = usePlayer((s) => s.state?.track ?? null);
  const status = usePlayer((s) => s.state?.status ?? "idle");
  const note = usePlaybackNote();
  const tapped = useTaps((s) => s.current);
  useEffect(() => followTaps(), []);
  // A tapped song on its way shows here, over what's still playing.
  const coming = getting(tapped) ? tapped : null;
  const colours = useArtColours(null, coming ? coming.thumb : track?.thumb);
  const playing = status === "playing" || status === "loading" || status === "buffering";
  const queueKey = usePlayer((s) => `${s.state?.queue.current?.itemId ?? ""}|${s.state?.track?.id ?? ""}`);
  const box = useRef<HTMLDivElement>(null);
  const song = useRef<HTMLSpanElement>(null);
  // Swipe sideways to change the song, up to open the player.
  const swipe = useMiniSwipe({
    box: () => box.current,
    song: () => song.current,
    songKey: queueKey,
    next: () => (tap("selection"), void player.next()),
    previous: () => (tap("selection"), void player.previous()),
    open: phone.openPlayer,
  });
  if (coming) return <MiniGetting tap={coming} meanwhile={track ? { title: track.title, playing } : null} />;
  if (!track) return null;
  const style = { "--ph-tint": colours?.vivid ?? "var(--color-bg-overlay)" } as CSSProperties;
  return (
    <div ref={box} className="ph-mini is-swipeable" style={style} data-testid="mini-player" {...swipe}>
      <button type="button" className="ph-mini__open" aria-label={`Now playing: ${track.title} by ${trackArtistLine(track)}. Open the player`} onClick={phone.openPlayer}>
        {/* What slides on a sideways swipe, kept inside the button's edges. */}
        <span ref={song} className="ph-mini__slide">
          <span className="ph-mini__art">
            <Art path={track.thumb} size={44} sleeve={{ title: track.albumTitle, artist: track.artistTitle }} />
          </span>
          <span className="ph-mini__text">
            <span className="ph-mini__title">{track.title}</span>
            <span className="ph-mini__artist">
              <span className="ph-mini__artist-name">{note ?? trackArtistLine(track)}</span>
            </span>
          </span>
        </span>
      </button>
      <OutputButton compact />
      <PlayPause playing={playing} />
      <ProgressLine className="ph-mini__progress" />
    </div>
  );
}

function PlayPause({ playing, what }: { playing: boolean; what?: string }) {
  return (
    <button
      type="button"
      className="ph-icon-btn ph-mini__play"
      aria-label={`${playing ? "Pause" : "Play"}${what ? ` ${what}` : ""}`}
      onClick={() => {
        tap();
        void player.toggle();
      }}
    >
      {playing ? <Pause size={24} fill="currentColor" aria-hidden="true" /> : <Play size={24} fill="currentColor" aria-hidden="true" />}
    </button>
  );
}

/**
 * A tapped song on its way, with the step in words. The button still
 * pauses what's playing meanwhile, or puts away one that has to wait.
 */
function MiniGetting({ tap: t, meanwhile }: { tap: Tap; meanwhile: { title: string; playing: boolean } | null }) {
  const label = gettingLabel(t.phase, t.progress, t.message);
  return (
    <div className="ph-mini" data-testid="mini-player">
      <button type="button" className="ph-mini__open" aria-label={`Getting ${t.title} by ${t.artist}. Open the player`} onClick={phone.openPlayer}>
        <span className="ph-mini__art">
          <Art path={t.thumb} size={44} sleeve={{ title: t.album, artist: t.artist }} />
        </span>
        <span className="ph-mini__text">
          <span className="ph-mini__title">{t.title}</span>
          <span className="ph-mini__artist">
            <span className="ph-mini__artist-name">{label === "Not out yet" ? t.message?.split(". ")[0] : `${label} · ${t.artist}`}</span>
          </span>
        </span>
      </button>
      {stuck(t) ? (
        <button type="button" className="ph-icon-btn" aria-label={`Put away ${t.title}`} onClick={dismissTap}>
          <X size={22} aria-hidden="true" />
        </button>
      ) : (
        meanwhile && <PlayPause playing={meanwhile.playing} what={meanwhile.title} />
      )}
      <GettingLine tap={t} />
    </div>
  );
}
