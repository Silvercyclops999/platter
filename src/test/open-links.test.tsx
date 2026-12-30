/**
 * A music link another app sent, opened in Platter through a platter://open
 * link (the phone's share shortcut makes one): Search looks up what it
 * points at, with the player out of the way, even when Search is already open.
 */
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS, type DeepLinkOpen } from "../lib/types";
import { usePhoneForm } from "../phone/form";
import { PhoneSearch } from "../phone/pages/Search";
import { usePhoneUi } from "../phone/phoneUi";
import { linkIn, useMusicLinks } from "../stores/musicLinks";
import { nav, useRouter } from "../stores/router";
import { useSettings } from "../stores/settings";
import { openDeepLink } from "../stores/share";
import { useToasts } from "../stores/toasts";

const mock = backend as MockBackend;
const SLOW = { timeout: 5000 };
const route = () => useRouter.getState().entries[useRouter.getState().index].route;
const LINK = "https://www.deezer.com/en/track/3135556";
const opened = (search: string): DeepLinkOpen => ({ status: "open", kind: null, id: null, albumId: null, atSeconds: null, search });

beforeEach(() => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS } });
  useMusicLinks.setState({ from: null });
  useToasts.setState({ toasts: [] });
  useRouter.getState().reset({ name: "home" });
});
afterEach(() => vi.restoreAllMocks());

describe("the link inside shared text", () => {
  it("finds the music link among other words, or keeps the words", () => {
    expect(linkIn(LINK)).toBe(LINK);
    expect(linkIn(`Listen to this ${LINK}!`)).toBe(LINK);
    expect(linkIn(`(${LINK})`)).toBe(LINK);
    expect(linkIn("  Night Drive by Someone  ")).toBe("Night Drive by Someone");
    expect(linkIn("see https://example.com/track/1")).toBe("see https://example.com/track/1");
  });
});

describe("opening it", () => {
  it("goes to Search with the link, which then looks up what it points at", async () => {
    const want = await mock.musicLinkFind(LINK);
    await openDeepLink(opened(`Check this out ${LINK}`));
    expect(route()).toEqual({ name: "search", query: LINK });
    render(<PhoneSearch />);
    const field = screen.getByRole("searchbox", { name: "Search your library" });
    await waitFor(() => expect(field).toHaveValue(want.query), SLOW);
    expect(useToasts.getState().toasts).toEqual([]);
  });

  it("replaces what the phone's Search showed when it was already open", async () => {
    nav.go({ name: "search", query: "old words" });
    render(<PhoneSearch />);
    const field = screen.getByRole("searchbox", { name: "Search your library" });
    expect(field).toHaveValue("old words");
    const want = await mock.musicLinkFind(LINK);
    await act(() => openDeepLink(opened(LINK)));
    await waitFor(() => expect(field).toHaveValue(want.query), SLOW);
  });

  it("on the phone the player and sheets step aside so Search shows", async () => {
    usePhoneForm.setState({ phone: true });
    usePhoneUi.setState({ nowPlaying: true, lyrics: true, sheets: [{ kind: "queue" }] });
    try {
      await openDeepLink(opened(LINK));
      expect(usePhoneUi.getState()).toMatchObject({ nowPlaying: false, lyrics: false, sheets: [] });
      expect(route()).toEqual({ name: "search", query: LINK });
    } finally {
      usePhoneForm.setState({ phone: false });
    }
  });

  it("the same link sent again after clearing the box shows again", async () => {
    nav.go({ name: "search", query: LINK });
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, musicLinks: false } });
    render(<PhoneSearch />);
    const field = screen.getByRole("searchbox", { name: "Search your library" });
    act(() => void fireEvent.change(field, { target: { value: "" } }));
    expect(field).toHaveValue("");
    await act(() => openDeepLink(opened(LINK)));
    expect(field).toHaveValue(LINK);
  });

  it("a link nobody knows says so on Search instead of failing quietly", async () => {
    vi.spyOn(mock, "musicLinkFind").mockRejectedValue({ kind: "notFound", message: "nothing" });
    await openDeepLink(opened(LINK));
    render(<PhoneSearch />);
    expect(await screen.findByText("Couldn't tell what that link is. Try typing the song's name instead.", undefined, SLOW)).toBeInTheDocument();
  });

  it("with links off in Settings, the words are searched as sent", async () => {
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, musicLinks: false } });
    const find = vi.spyOn(mock, "musicLinkFind");
    await openDeepLink(opened(LINK));
    render(<PhoneSearch />);
    expect(screen.getByRole("searchbox", { name: "Search your library" })).toHaveValue(LINK);
    await new Promise((r) => setTimeout(r, 400));
    expect(find).not.toHaveBeenCalled();
  });
});
