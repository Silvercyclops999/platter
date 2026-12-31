/**
 * Music links from other apps pasted into Search, on the computer and the
 * phone: the link is looked up and Search shows what it points at, a link
 * nobody knows says so, and the setting turns it off.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS } from "../lib/types";
import { SearchPage } from "../pages/SearchPage";
import { PhoneSearch } from "../phone/pages/Search";
import { SearchBox } from "../shell/SearchBox";
import { MainView } from "../shell/MainView";
import { isMusicLink, useMusicLinks } from "../stores/musicLinks";
import { useRouter } from "../stores/router";
import { useSettings } from "../stores/settings";
import { useUi } from "../stores/ui";

const mock = backend as MockBackend;
const SLOW = { timeout: 5000 };
const route = () => useRouter.getState().entries[useRouter.getState().index].route;
const SONG_LINK = "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=x1";

beforeEach(() => {
  useUi.setState({ menu: null });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
  useMusicLinks.setState({ from: null });
  useRouter.getState().reset({ name: "home" });
});
afterEach(() => vi.restoreAllMocks());

/** What the mock says a link points at. */
const pointsAt = (url: string) => mock.musicLinkFind(url);

describe("which text is a link", () => {
  it("reads the music services' links, not other text or sites", () => {
    expect(isMusicLink(SONG_LINK)).toBe(true);
    expect(isMusicLink("music.apple.com/us/album/x/1?i=2")).toBe(true);
    expect(isMusicLink("https://www.deezer.com/en/track/3135556")).toBe(true);
    expect(isMusicLink("https://youtu.be/abc")).toBe(true);
    expect(isMusicLink("juice wrld")).toBe(false);
    expect(isMusicLink("https://example.com/track/1")).toBe(false);
    expect(isMusicLink("https://open.spotify.com/")).toBe(false);
    expect(isMusicLink("https://open.spotify.com.evil.example/track/1")).toBe(false);
  });
});

describe("on the computer", () => {
  it("pasting a link in the box opens results for what it points at", async () => {
    const want = await pointsAt(SONG_LINK);
    render(
      <>
        <SearchBox />
        <MainView />
      </>,
    );
    fireEvent.change(screen.getByRole("combobox", { name: "Search" }), { target: { value: SONG_LINK } });
    await waitFor(() => expect(route()).toEqual({ name: "search", query: want.query }), SLOW);
    expect(await screen.findByText(`From the link: ${want.title} by ${want.artist}`, undefined, SLOW)).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: `Results for “${want.query}”` })).toBeInTheDocument();
  });

  it("Enter right after pasting a long link keeps the link whole", () => {
    render(<SearchBox />);
    const long = `${SONG_LINK}&${"utm_source=a".repeat(25)}`;
    expect(long.length).toBeGreaterThan(200);
    const box = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(box, { target: { value: long } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(route()).toEqual({ name: "search", query: long });
    expect(useRouter.getState().entries.filter((e) => e.route.name === "search")).toHaveLength(1);
  });

  it("a link nobody knows says so and searches nothing", async () => {
    const search = vi.spyOn(mock, "search");
    render(<SearchPage query="https://open.spotify.com/track/unknown" />);
    expect(await screen.findByText("That link didn't open", undefined, SLOW)).toBeInTheDocument();
    expect(screen.getByText(/Try typing the song's name instead/)).toBeInTheDocument();
    expect(search).not.toHaveBeenCalled();
  });

  it("off in Settings, a link is searched as typed", async () => {
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, musicLinks: false } });
    const find = vi.spyOn(mock, "musicLinkFind");
    render(<SearchPage query={SONG_LINK} />);
    expect(await screen.findByRole("heading", { name: `Results for “${SONG_LINK}”` }, SLOW)).toBeInTheDocument();
    expect(find).not.toHaveBeenCalled();
  });
});

describe("on the phone", () => {
  it("a pasted link turns into the song's name and its results", async () => {
    const want = await pointsAt(SONG_LINK);
    useRouter.getState().reset({ name: "search" });
    render(<PhoneSearch />);
    const field = screen.getByRole("searchbox", { name: "Search your library" });
    act(() => field.focus());
    fireEvent.change(field, { target: { value: SONG_LINK } });
    await waitFor(() => expect(field).toHaveValue(want.query), SLOW);
    // The keyboard steps aside for what was found.
    expect(field).not.toHaveFocus();
    expect(screen.getByText(`From the link: ${want.title} by ${want.artist}`)).toBeInTheDocument();
    const results = await screen.findByRole("region", { name: "Results" }, SLOW);
    expect(await within(results).findAllByText(want.title, undefined, SLOW)).not.toHaveLength(0);
    // Typing something else drops the line.
    fireEvent.change(field, { target: { value: "something else" } });
    expect(screen.queryByText(/^From the link:/)).toBeNull();
  });

  it("an unknown link says so in place of recent searches", async () => {
    useRouter.getState().reset({ name: "search" });
    render(<PhoneSearch />);
    fireEvent.change(screen.getByRole("searchbox", { name: "Search your library" }), { target: { value: "https://tidal.com/browse/track/unknown" } });
    expect(await screen.findByText(/Couldn't tell what that link is/, undefined, SLOW)).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Recent searches" })).toBeNull();
  });
});
