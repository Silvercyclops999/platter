/**
 * Songs that fit: library songs in a playlist's style at the end of your own
 * playlists, on the computer and the phone. Add puts one in and it leaves
 * the list, Refresh brings others, the setting turns it off, and a failed
 * lookup or add is faked.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { Toaster } from "../components/Toast";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS } from "../lib/types";
import { PlaylistPage } from "../pages/PlaylistPage";
import { usePhoneForm } from "../phone/form";
import { PhoneLiked, PhonePlaylist } from "../phone/pages/Playlist";
import { connectApp } from "../stores/app";
import { player } from "../stores/player";
import { useSettings } from "../stores/settings";
import { useToasts } from "../stores/toasts";
import { useUi } from "../stores/ui";

const mock = backend as MockBackend;
const SLOW = { timeout: 6000 };

let disconnect: () => void;
beforeAll(() => {
  disconnect = connectApp(mock);
});
afterAll(() => disconnect());

beforeEach(() => {
  useToasts.setState({ toasts: [] });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
});
afterEach(() => vi.restoreAllMocks());

async function playlistOf(n: number) {
  return backend.playlistCreate(`Fits ${Math.random()}`, mock.fx.tracks.slice(0, n).map((t) => t.id));
}

/** The list, once its songs are in (it shows placeholders first). */
async function fitsList() {
  const list = await screen.findByRole("list", { name: "Songs that fit" }, SLOW);
  await within(list).findAllByRole("button", { name: /^Add / }, SLOW);
  return list;
}

describe("songs that fit, on the computer", () => {
  it("offers songs the playlist doesn't have; Add puts one in and it leaves the list", async () => {
    const pl = await playlistOf(3);
    render(
      <>
        <PlaylistPage id={pl.id} />
        <Toaster />
      </>,
    );
    const list = await fitsList();
    const have = new Set(mock.fx.tracks.slice(0, 3).map((t) => t.id));
    const rows = within(list).getAllByRole("listitem");
    expect(rows.length).toBeGreaterThan(0);
    const first = within(rows[0]).getByRole("button", { name: /^Add / });
    const title = first.getAttribute("aria-label")!.replace(/^Add (.*) to .*$/, "$1");
    const track = mock.fx.tracks.find((t) => t.title === title)!;
    expect(have.has(track.id)).toBe(false);
    fireEvent.click(first);
    await waitFor(async () => expect((await backend.playlistPage(pl.id)).tracks.map((t) => t.id)).toContain(track.id));
    expect(within(list).queryByRole("button", { name: `Add ${title} to ${pl.title}` })).toBeNull();
  });

  it("Refresh brings songs not offered before", async () => {
    const pl = await playlistOf(2);
    const ask = vi.spyOn(mock, "playlistFits");
    render(<PlaylistPage id={pl.id} />);
    await fitsList();
    const firstIds = (await ask.mock.results[0].value).map((t: { id: string }) => t.id);
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(ask).toHaveBeenCalledTimes(2));
    expect(ask.mock.calls[1][1]).toEqual(firstIds);
  });

  it("once every song is added, the section stays with Refresh", async () => {
    const pl = await playlistOf(2);
    vi.spyOn(mock, "playlistFits").mockImplementationOnce(async (_id, shown) => mock.fx.tracks.filter((t) => !shown.includes(t.id)).slice(20, 21));
    render(<PlaylistPage id={pl.id} />);
    const list = await fitsList();
    fireEvent.click(within(list).getByRole("button", { name: /^Add / }));
    expect(await screen.findByText("That's all for now. Refresh for others.", undefined, SLOW)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeInTheDocument();
  });

  it("a song plays from its cover", async () => {
    const pl = await playlistOf(2);
    const play = vi.spyOn(player, "playTracks").mockResolvedValue(undefined);
    render(<PlaylistPage id={pl.id} />);
    const list = await fitsList();
    fireEvent.click(within(list).getAllByRole("button", { name: /^Play / })[0]);
    // From there down the list, as in any list of songs.
    expect(play).toHaveBeenCalledTimes(1);
    expect(play.mock.calls[0][0].length).toBeGreaterThan(1);
    expect(play.mock.calls[0][1]).toBe(play.mock.calls[0][0][0]);
  });

  it("a right click opens the song's menu", async () => {
    const pl = await playlistOf(2);
    render(<PlaylistPage id={pl.id} />);
    const list = await fitsList();
    fireEvent.contextMenu(within(list).getAllByRole("listitem")[0]);
    expect(useUi.getState().menu?.items.map((i) => i.label)).toContain("Add to queue");
    act(() => useUi.setState({ menu: null }));
  });

  it("stays hidden when the setting is off, on an empty playlist, and when the lookup fails", async () => {
    act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, playlistFits: false } }));
    const pl = await playlistOf(2);
    const ask = vi.spyOn(mock, "playlistFits");
    const { unmount } = render(<PlaylistPage id={pl.id} />);
    expect(await screen.findByRole("heading", { name: pl.title }, SLOW)).toBeInTheDocument();
    expect(ask).not.toHaveBeenCalled();
    unmount();

    act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS } }));
    const empty = await backend.playlistCreate("Nothing yet", []);
    const e = render(<PlaylistPage id={empty.id} />);
    expect(await screen.findByText("Let's find something for your playlist", undefined, SLOW)).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Songs that fit" })).toBeNull();
    e.unmount();

    ask.mockRejectedValueOnce(new Error("lost the server"));
    render(<PlaylistPage id={pl.id} />);
    expect(await screen.findByRole("heading", { name: pl.title }, SLOW)).toBeInTheDocument();
    await waitFor(() => expect(ask).toHaveBeenCalled());
    expect(screen.queryByRole("heading", { name: "Songs that fit" })).toBeNull();
  });

  it("a failed add puts the song back and says so", async () => {
    const pl = await playlistOf(2);
    vi.spyOn(mock, "playlistAdd").mockRejectedValueOnce(new Error("Plex said no"));
    render(
      <>
        <PlaylistPage id={pl.id} />
        <Toaster />
      </>,
    );
    const list = await fitsList();
    const add = within(list).getAllByRole("button", { name: /^Add / })[0];
    const label = add.getAttribute("aria-label")!;
    fireEvent.click(add);
    await waitFor(() => expect(useToasts.getState().toasts.some((t) => t.message.startsWith("Couldn't add to"))).toBe(true));
    expect(await within(list).findByRole("button", { name: label })).toBeInTheDocument();
  });
});

describe("songs that fit, on the phone", () => {
  beforeEach(() => act(() => usePhoneForm.setState({ phone: true })));
  afterEach(() => act(() => usePhoneForm.setState({ phone: false })));

  it("shows under your playlist; + adds the song", async () => {
    const pl = await playlistOf(3);
    render(<PhonePlaylist id={pl.id} />);
    const list = await fitsList();
    const add = within(list).getAllByRole("button", { name: /^Add / })[0];
    const title = add.getAttribute("aria-label")!.replace(/^Add (.*) to .*$/, "$1");
    fireEvent.click(add);
    await waitFor(async () => expect((await backend.playlistPage(pl.id)).tracks.map((t) => t.title)).toContain(title));
  });

  it("isn't offered on Liked Songs", async () => {
    const ask = vi.spyOn(mock, "playlistFits");
    render(<PhoneLiked />);
    expect(await screen.findByRole("heading", { name: "Liked Songs" }, SLOW)).toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 300));
    expect(ask).not.toHaveBeenCalled();
  });
});
