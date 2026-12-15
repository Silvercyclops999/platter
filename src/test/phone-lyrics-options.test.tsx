/**
 * The phone's lyrics options: the ⋯ at the top of full screen lyrics opens
 * Timing is off, Wrong lyrics?, writing your own and Translate, as the
 * computer's menu does.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { mockLyricsKind } from "../lib/mock/details";
import { DEFAULT_SETTINGS, type PlayerState, type QueueItem, type Track } from "../lib/types";
import { usePhoneForm } from "../phone/form";
import { PhoneShell } from "../phone/PhoneShell";
import { phone, usePhoneUi } from "../phone/phoneUi";
import { clearLyricsCache } from "../shell/lyrics";
import { clearTranslations } from "../shell/lyricExtras";
import { OPTIONS_LABEL, TIMING_ITEM } from "../shell/LyricsTrust";
import { useLyricsEditor } from "../stores/lyricsEditor";
import { usePlayer } from "../stores/player";
import { useRouter } from "../stores/router";
import { loadSettings } from "../stores/settings";
import { useWrongLyrics } from "../stores/wrongLyrics";

const mock = backend as MockBackend;
const item = (t: Track, i: number): QueueItem => ({ itemId: `q${i}`, track: t, source: "context" });
const byKind = (k: string) => mock.fx.tracks.find((t) => mockLyricsKind(t.id) === k && t.durationMs > 120_000)!;

function play(t: Track) {
  const s: PlayerState = {
    status: "paused",
    track: t,
    positionMs: 30_000,
    durationMs: t.durationMs,
    volume: 0.5,
    muted: false,
    shuffle: false,
    shuffledContexts: [],
    repeat: "off",
    queue: { current: item(t, 0), userQueue: [], nextUp: [], history: [], context: null },
  };
  act(() => usePlayer.setState({ state: s, local: s, positionMs: s.positionMs, durationMs: s.durationMs, remote: null }));
}

async function withSettings(more: Partial<typeof DEFAULT_SETTINGS> = {}) {
  await backend.settingsSet({ ...DEFAULT_SETTINGS, ...more });
  await loadSettings();
}

async function openLyrics(t: Track) {
  play(t);
  render(<PhoneShell />);
  act(() => {
    phone.openPlayer();
    phone.openLyrics();
  });
  return screen.findByRole("dialog", { name: "Lyrics" });
}

async function options(): Promise<HTMLElement> {
  const dialog = await screen.findByRole("dialog", { name: "Lyrics" });
  fireEvent.click(await within(dialog).findByRole("button", { name: OPTIONS_LABEL }));
  return screen.findByRole("list", { name: OPTIONS_LABEL });
}

beforeEach(async () => {
  clearLyricsCache();
  clearTranslations();
  usePhoneForm.setState({ phone: true });
  usePhoneUi.setState({ tab: "home", nowPlaying: false, lyrics: false, sheets: [] });
  useRouter.getState().reset({ name: "home" });
  useWrongLyrics.setState({ track: null, tapping: null, offsets: {} });
  useLyricsEditor.setState({ track: null });
  await withSettings();
});

afterEach(() => {
  usePhoneForm.setState({ phone: false });
  vi.restoreAllMocks();
});

describe("phone lyrics options", () => {
  it("timed lyrics offer the timing, wrong lyrics and writing your own", async () => {
    await openLyrics(byKind("lines"));
    const list = await options();
    const labels = within(list).getAllByRole("button").map((b) => b.textContent);
    expect(labels).toEqual([TIMING_ITEM, "Wrong lyrics?", "Write your own"]);
  });

  it("untimed lyrics have no timing to move", async () => {
    await openLyrics(byKind("plain"));
    const list = await options();
    expect(within(list).queryByRole("button", { name: TIMING_ITEM })).not.toBeInTheDocument();
  });

  it("Timing is off moves the lyrics half a second a press and resets", async () => {
    const t = byKind("lines");
    await openLyrics(t);
    const set = vi.spyOn(backend, "lyricsOffset");
    fireEvent.click(within(await options()).getByRole("button", { name: TIMING_ITEM }));
    const bar = await screen.findByRole("toolbar", { name: "Lyrics timing" });
    fireEvent.click(within(bar).getByRole("button", { name: "Show lyrics 0.5 seconds later" }));
    await waitFor(() => expect(set).toHaveBeenLastCalledWith(t.id, 500));
    const reset = await within(bar).findByRole("button", { name: /Timing moved \+0\.5 s/ });
    fireEvent.click(reset);
    await waitFor(() => expect(set).toHaveBeenLastCalledWith(t.id, 0));
    fireEvent.click(within(bar).getByRole("button", { name: "Done" }));
    expect(screen.queryByRole("toolbar", { name: "Lyrics timing" })).not.toBeInTheDocument();
  });

  it("Wrong lyrics? opens the picker for this song", async () => {
    const t = byKind("lines");
    await openLyrics(t);
    fireEvent.click(within(await options()).getByRole("button", { name: "Wrong lyrics?" }));
    expect(useWrongLyrics.getState().track?.id).toBe(t.id);
  });

  it("Write your own closes the lyrics and opens the editor", async () => {
    const t = byKind("lines");
    await openLyrics(t);
    fireEvent.click(within(await options()).getByRole("button", { name: "Write your own" }));
    expect(useLyricsEditor.getState().track?.id).toBe(t.id);
    expect(usePhoneUi.getState().lyrics).toBe(false);
  });

  it("Translate shows each line's translation under it, and Hide translation takes it away", async () => {
    await withSettings({ translationService: "https://tr.example.com", translateTo: "fr" });
    const t = byKind("lines");
    const dialog = await openLyrics(t);
    fireEvent.click(within(await options()).getByRole("button", { name: "Translate" }));
    await waitFor(() => expect(dialog.querySelector(".ph-lyric__extra--trans")).toBeTruthy());
    fireEvent.click(within(await options()).getByRole("button", { name: "Hide translation" }));
    await waitFor(() => expect(dialog.querySelector(".ph-lyric__extra--trans")).toBeNull());
  });

  it("no ⋯ while there are no lyrics", async () => {
    const none = mock.fx.tracks.find((t) => mockLyricsKind(t.id) === "none");
    if (!none) return;
    const dialog = await openLyrics(none);
    await within(dialog).findByText(/No lyrics|Writing down/);
    expect(within(dialog).queryByRole("button", { name: OPTIONS_LABEL })).not.toBeInTheDocument();
  });
});
