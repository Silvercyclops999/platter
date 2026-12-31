/**
 * What holding a record, a playlist or an artist opens on the phone, what an
 * artist's menu does, and the song menu's extra rows while now playing is
 * open. The press itself is pinned in phone-gestures.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import type { Artist } from "../lib/types";
import { usePhoneForm } from "../phone/form";
import { holdAction } from "../phone/gestures";
import { holdForRoute } from "../phone/holdMenus";
import { PhoneArtistShelf } from "../phone/pages/ArtistShelf";
import { PhoneBookmarks } from "../phone/pages/Bookmarks";
import { PhoneRecents } from "../phone/pages/Recents";
import { PhoneSearch } from "../phone/pages/Search";
import { PhonePlaylist } from "../phone/pages/Playlist";
import { SheetHost, TrackSheet } from "../phone/Sheets";
import { phone, usePhoneUi } from "../phone/phoneUi";
import { useCurate } from "../stores/curate";
import { player, usePlayer } from "../stores/player";
import { useSocial } from "../stores/social";
import { useToasts } from "../stores/toasts";

const mock = backend as MockBackend;
const SLOW = { timeout: 6000 };
const top = () => usePhoneUi.getState().sheets.slice(-1)[0];
const artist = () => mock.fx.artists[0] as Artist;

beforeEach(() => {
  act(() => {
    usePhoneForm.setState({ phone: true });
    usePhoneUi.setState({ sheets: [], nowPlaying: false, lyrics: false });
    useSocial.setState({ followIds: new Set() });
    useToasts.setState({ toasts: [] });
  });
});

afterEach(() => {
  vi.restoreAllMocks();
  act(() => {
    usePhoneUi.setState({ sheets: [], nowPlaying: false });
    usePhoneForm.setState({ phone: false });
  });
});

describe("holding something that leads to a page", () => {
  it("an artist's menu opens at once from what the tile shows; a mix has none", () => {
    act(() => holdForRoute({ name: "artist", id: "7" }, { title: "Vesper Lowe", thumb: "/t" })!());
    expect(top()).toEqual({ kind: "artist", artist: { id: "7", title: "Vesper Lowe", thumb: "/t" } });
    expect(holdForRoute({ name: "liked" }, { title: "Liked Songs", thumb: null })).toBeUndefined();
    expect(holdForRoute({ name: "playlist", id: "blend:1" }, { title: "Us", thumb: null })).toBeUndefined();
  });

  it("recents, bookmarks and recent searches answer a hold", async () => {
    const album = mock.fx.albums[0];
    vi.spyOn(backend, "recents").mockResolvedValue([{ kind: "context", item: { kind: "artist", artist: artist() }, at: Date.now(), tracks: [mock.fx.tracks[0]] } as never]);
    const recents = render(<PhoneRecents />);
    const row = (await within(recents.container).findAllByText(artist().title, undefined, SLOW))[0];
    act(() => holdAction(row, document.body)!());
    expect(top()).toMatchObject({ kind: "artist", artist: { id: artist().id } });
    recents.unmount();
    act(() => useCurate.setState({ bookmarks: [{ id: "b1", kind: "page", page: "album", target: album.id, title: album.title, createdAt: 1 } as never] }));
    const marks = render(<PhoneBookmarks />);
    act(() => holdAction(within(marks.container).getByText(album.title), document.body)!());
    await waitFor(() => expect(top()).toMatchObject({ kind: "album", album: { id: album.id } }), SLOW);
    marks.unmount();
    vi.spyOn(backend, "searchRecents").mockResolvedValue([{ kind: "artist", artist: artist() }] as never);
    act(() => phone.closeSheets());
    const search = render(<PhoneSearch />);
    const hit = await within(search.container).findByText(artist().title, undefined, SLOW);
    act(() => holdAction(hit, document.body)!());
    expect(top()).toMatchObject({ kind: "artist", artist: { id: artist().id } });
  });

  it("artists in Fans also like answer a hold", async () => {
    const page = await backend.artistPage("100");
    render(<PhoneArtistShelf id="100" shelf="fansAlsoLike" />);
    const tile = await screen.findByRole("button", { name: new RegExp(`^${page.similar[0].title}`) }, SLOW);
    act(() => holdAction(tile, document.body)!());
    expect(top()).toMatchObject({ kind: "artist", artist: { id: page.similar[0].id } });
  });
});

describe("an artist's menu", () => {
  const open = () => {
    render(<SheetHost />);
    act(() => phone.show({ kind: "artist", artist: artist() }));
    return screen.getByRole("dialog", { name: artist().title });
  };

  it("plays their radio, and follows or unfollows them", () => {
    const radio = vi.spyOn(player, "playRadio").mockResolvedValue(undefined as never);
    fireEvent.click(within(open()).getByRole("button", { name: "Artist radio" }));
    expect(radio).toHaveBeenCalledWith(`artist:${artist().id}`);
    expect(usePhoneUi.getState().sheets).toEqual([]);
    act(() => useSocial.setState({ followIds: new Set([artist().id]) }));
    act(() => phone.show({ kind: "artist", artist: artist() }));
    expect(screen.getByRole("button", { name: "Unfollow" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Follow" })).toBeNull();
  });

  it("puts their top songs in the queue, and says so when they can't be read", async () => {
    const add = vi.spyOn(player, "addToQueue").mockResolvedValue(undefined as never);
    const sheet = open();
    const popular = (await backend.artistPage(artist().id)).popular;
    fireEvent.click(within(sheet).getByRole("button", { name: "Add top songs to queue" }));
    await waitFor(() => expect(add).toHaveBeenCalled());
    expect((add.mock.calls[0][0] as { id: string }[]).map((t) => t.id)).toEqual(popular.map((t) => t.id));
    vi.spyOn(backend, "artistPage").mockRejectedValueOnce({ kind: "network", message: "offline" });
    act(() => phone.show({ kind: "artist", artist: artist() }));
    fireEvent.click(screen.getByRole("button", { name: "Add top songs to queue" }));
    await waitFor(() => expect(useToasts.getState().toasts.map((t) => t.message).join()).toMatch(/Couldn't add .* to the queue/));
  });
});

describe("a playlist's menu", () => {
  it("offers Change the order only from the page that can do it", () => {
    const pl = mock.fx.playlists.find((p) => !p.smart)!;
    render(<SheetHost />);
    act(() => phone.show({ kind: "playlist", playlist: pl }));
    expect(screen.queryByRole("button", { name: "Change the order" })).toBeNull();
    const onReorder = vi.fn();
    act(() => phone.show({ kind: "playlist", playlist: pl, onReorder }));
    fireEvent.click(screen.getByRole("button", { name: "Change the order" }));
    expect(onReorder).toHaveBeenCalledTimes(1);
  });
});

describe("Songs that fit on the phone", () => {
  it("each row adds with +, holds for its menu, and plays on down the list", async () => {
    const pl = mock.fx.playlists.find((p) => !p.smart && (mock.fx.playlistTracks.get(p.id)?.length ?? 0) > 1)!;
    const play = vi.spyOn(player, "playTracks").mockResolvedValue(undefined);
    render(<PhonePlaylist id={pl.id} />);
    const list = await screen.findByRole("list", { name: "Songs that fit" }, SLOW);
    const row = within(list).getAllByRole("listitem")[0];
    expect(within(row).getByRole("button", { name: /^Add / })).toBeInTheDocument();
    const main = within(row).getAllByRole("button")[0];
    act(() => holdAction(main, document.body)!());
    const sheet = top();
    expect(sheet?.kind).toBe("track");
    fireEvent.click(main);
    const [ids, start] = play.mock.calls[0];
    expect(ids.length).toBeGreaterThan(1);
    expect(sheet?.kind === "track" && sheet.track.id).toBe(start);
  });
});

describe("the playing song's menu", () => {
  it("leaves out Lyrics and the queue while now playing, which has both, is open", () => {
    const track = mock.fx.tracks[0];
    const was = usePlayer.getState().state;
    act(() => usePlayer.setState({ state: { ...(was ?? {}), track } as never }));
    const { unmount } = render(<TrackSheet track={track} />);
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    expect(screen.getByRole("button", { name: "Go to queue" })).toBeInTheDocument();
    unmount();
    act(() => usePhoneUi.setState({ nowPlaying: true }));
    render(<TrackSheet track={track} />);
    fireEvent.click(screen.getByRole("button", { name: "More" }));
    expect(screen.queryByRole("button", { name: "Lyrics" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Go to queue" })).toBeNull();
    act(() => usePlayer.setState({ state: was }));
  });
});
