/**
 * While the server is out of reach the player says so where the artist and
 * the times are, for as long as it lasts. A song that takes a while to load
 * says that too; a normal start doesn't.
 */
import { act, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { Toaster } from "../components/Toast";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { LOADING_AFTER_MS, LOADING_NOTE, WAITING_NOTE } from "../lib/playbackNote";
import type { PlayerState } from "../lib/types";
import { MiniPlayer } from "../phone/MiniPlayer";
import { PhoneSeek } from "../phone/NowPlaying";
import { connectPlayer, usePlayer, withRemote } from "../stores/player";
import { useToasts } from "../stores/toasts";

const mock = backend as MockBackend;
const track = mock.fx.tracks[0];
let disconnect: () => void;

beforeAll(async () => {
  disconnect = connectPlayer(mock);
  await waitFor(() => expect(usePlayer.getState().state).not.toBeNull());
});
afterAll(() => disconnect());
afterEach(() => {
  vi.useRealTimers();
  useToasts.setState({ toasts: [] });
});

function now(p: Partial<PlayerState>) {
  const s = usePlayer.getState().local!;
  act(() => usePlayer.getState().set({ ...s, track, durationMs: track.durationMs, waiting: false, ...p }));
}

describe("what the player is held up by", () => {
  it("says it's waiting for a connection, and stops saying it once the music plays on", () => {
    now({ status: "buffering", waiting: true });
    render(
      <>
        <MiniPlayer />
        <PhoneSeek />
      </>,
    );
    expect(screen.getAllByText(WAITING_NOTE)).toHaveLength(2);
    // A try in between doesn't make it flicker.
    now({ status: "loading", waiting: true });
    expect(screen.getAllByText(WAITING_NOTE)).toHaveLength(2);
    now({ status: "playing" });
    expect(screen.queryByText(WAITING_NOTE)).toBeNull();
  });

  it("mentions loading only when it takes a while", () => {
    vi.useFakeTimers();
    now({ status: "loading" });
    render(<PhoneSeek />);
    expect(screen.queryByText(LOADING_NOTE)).toBeNull();
    act(() => void vi.advanceTimersByTime(LOADING_AFTER_MS + 10));
    expect(screen.getByText(LOADING_NOTE)).toBeInTheDocument();
    now({ status: "playing" });
    expect(screen.queryByText(LOADING_NOTE)).toBeNull();
  });

  it("doesn't pop up a message for what the player already says", () => {
    render(<Toaster />);
    now({ status: "buffering", waiting: true });
    act(() => mock.emit("player://error", { trackId: track.id, kind: "waiting", message: "Can't reach your server. The music plays on when it's back." }));
    expect(useToasts.getState().toasts).toHaveLength(0);
    // The next song saved here plays instead: that is said.
    act(() => mock.emit("player://error", { trackId: track.id, kind: "network", message: "Skipped: can't reach your server. Playing the next song saved here." }));
    expect(useToasts.getState().toasts).toHaveLength(1);
    useToasts.setState({ toasts: [] });
    now({ status: "paused" });
    act(() => mock.emit("player://error", { trackId: track.id, kind: "network", message: "Paused: can't reach your server. Press play to try again." }));
    expect(useToasts.getState().toasts).toHaveLength(1);
  });

  it("is about this device only", () => {
    now({ status: "buffering", waiting: true });
    const remote = { status: "playing", track, positionMs: 0, durationMs: track.durationMs, shuffle: false, repeat: "off" } as never;
    expect(withRemote(usePlayer.getState().local, remote)?.waiting).toBe(false);
  });
});
