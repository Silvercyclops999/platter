/**
 * Adding songs to your own playlist on the phone: the + by the playlist's
 * buttons (and its More sheet) opens a search, + adds a song and turns into
 * a check, songs already there show the check, and a failed add or search
 * says so. An empty playlist offers the same search.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { usePhoneForm } from "../phone/form";
import { PhonePlaylist } from "../phone/pages/Playlist";
import { SheetHost } from "../phone/Sheets";
import { usePhoneUi } from "../phone/phoneUi";
import { useToasts } from "../stores/toasts";

const mock = backend as MockBackend;
const SLOW = { timeout: 6000 };

beforeEach(() => {
  act(() => {
    usePhoneForm.setState({ phone: true });
    usePhoneUi.setState({ sheets: [] });
    useToasts.setState({ toasts: [] });
  });
});
afterEach(() => {
  vi.restoreAllMocks();
  act(() => usePhoneForm.setState({ phone: false }));
});

/** A playlist of yours with one song, and a song of the library it doesn't have. */
async function setUp() {
  const all = (await backend.search({ query: "a", filter: "songs", limit: 40 })).songs;
  const [inIt, other] = [all[0], all.find((t) => t.title !== all[0].title)!];
  const pl = await backend.playlistCreate("Road trip", [inIt.id]);
  return { pl, inIt, other };
}

function page(id: string) {
  return render(
    <>
      <PhonePlaylist id={id} />
      <SheetHost />
    </>,
  );
}

async function openSheet(title: string) {
  fireEvent.click(await screen.findByRole("button", { name: `Add songs to ${title}` }, SLOW));
  return screen.findByRole("searchbox", { name: "Search for songs" });
}

describe("adding songs to your playlist on the phone", () => {
  it("searches the library and adds a song, which turns into a check", async () => {
    const { pl, other } = await setUp();
    const add = vi.spyOn(mock, "playlistAdd");
    page(pl.id);
    const field = await openSheet("Road trip");
    expect(screen.getByText("Find songs in your library and tap + to add them.")).toBeInTheDocument();
    fireEvent.change(field, { target: { value: other.title } });
    const list = await screen.findByRole("list", { name: "Songs found" }, SLOW);
    fireEvent.click(within(list).getAllByRole("button", { name: `Add ${other.title} to Road trip` })[0]);
    await waitFor(() => expect(add).toHaveBeenCalledWith(pl.id, [expect.any(String)]));
    expect(await within(list).findAllByRole("button", { name: `${other.title} is in Road trip` })).not.toHaveLength(0);
    // The sheet stays open for the next one.
    expect(screen.getByRole("searchbox", { name: "Search for songs" })).toBeInTheDocument();
  });

  it("a song the playlist already has shows the check, not +", async () => {
    const { pl, inIt } = await setUp();
    page(pl.id);
    const field = await openSheet("Road trip");
    fireEvent.change(field, { target: { value: inIt.title } });
    const list = await screen.findByRole("list", { name: "Songs found" }, SLOW);
    await waitFor(() => expect(within(list).getAllByRole("button", { name: `${inIt.title} is in Road trip` }).length).toBeGreaterThan(0), SLOW);
  });

  it("a failed add says so and offers + again", async () => {
    const { pl, other } = await setUp();
    vi.spyOn(mock, "playlistAdd").mockRejectedValue({ kind: "network", message: "offline" });
    page(pl.id);
    const field = await openSheet("Road trip");
    fireEvent.change(field, { target: { value: other.title } });
    const list = await screen.findByRole("list", { name: "Songs found" }, SLOW);
    fireEvent.click(within(list).getAllByRole("button", { name: `Add ${other.title} to Road trip` })[0]);
    await waitFor(() => expect(useToasts.getState().toasts.some((t) => t.kind === "error" && /Couldn't add to Road trip/.test(t.message))).toBe(true));
    expect(within(list).getAllByRole("button", { name: `Add ${other.title} to Road trip` }).length).toBeGreaterThan(0);
  });

  it("adding waits until the playlist's songs are known, and a failed load offers to try again", async () => {
    const { pl, other } = await setUp();
    page(pl.id);
    const field = await openSheet("Road trip");
    const load = vi.spyOn(mock, "playlistPage").mockRejectedValue({ kind: "network", message: "offline" });
    const add = vi.spyOn(mock, "playlistAdd");
    // The sheet loads the playlist on its own: close and open it again with the load failing.
    act(() => usePhoneUi.setState({ sheets: [] }));
    const again = await openSheet("Road trip");
    expect(field).not.toBe(again);
    expect(await screen.findByRole("button", { name: "Couldn't load this playlist's songs. Try again" }, SLOW)).toBeInTheDocument();
    fireEvent.change(again, { target: { value: other.title } });
    const list = await screen.findByRole("list", { name: "Songs found" }, SLOW);
    const plus = within(list).getAllByRole("button", { name: `Add ${other.title} to Road trip` })[0];
    expect(plus).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(plus);
    expect(add).not.toHaveBeenCalled();
    load.mockRestore();
    fireEvent.click(screen.getByRole("button", { name: "Couldn't load this playlist's songs. Try again" }));
    await waitFor(() => expect(within(list).getAllByRole("button", { name: `Add ${other.title} to Road trip` })[0]).toHaveAttribute("aria-disabled", "false"), SLOW);
  });

  it("a search that fails says so", async () => {
    const { pl } = await setUp();
    page(pl.id);
    const field = await openSheet("Road trip");
    vi.spyOn(mock, "search").mockRejectedValue({ kind: "network", message: "offline" });
    fireEvent.change(field, { target: { value: "night" } });
    expect(await screen.findByText("Couldn't search right now. Try again in a moment.", undefined, SLOW)).toBeInTheDocument();
  });

  it("nothing found says what was searched", async () => {
    const { pl } = await setUp();
    page(pl.id);
    const field = await openSheet("Road trip");
    fireEvent.change(field, { target: { value: "zzqqxx nothing" } });
    expect(await screen.findByText('No songs match "zzqqxx nothing".', undefined, SLOW)).toBeInTheDocument();
  });

  it("an empty playlist offers to find songs", async () => {
    const pl = await backend.playlistCreate("Empty one", []);
    page(pl.id);
    fireEvent.click(await screen.findByRole("button", { name: "Find songs for this playlist" }, SLOW));
    expect(await screen.findByRole("searchbox", { name: "Search for songs" })).toBeInTheDocument();
  });

  it("the playlist's More sheet has Add songs too", async () => {
    const { pl } = await setUp();
    page(pl.id);
    fireEvent.click(await screen.findByRole("button", { name: "More for Road trip" }, SLOW));
    fireEvent.click(await screen.findByRole("button", { name: "Add songs" }));
    expect(await screen.findByRole("searchbox", { name: "Search for songs" })).toBeInTheDocument();
    expect(usePhoneUi.getState().sheets.map((s) => s.kind)).toEqual(["addSongs"]);
  });

  it("smart playlists fill themselves, so they don't offer it", async () => {
    const saved = await backend.smartSave({
      title: "Played ones",
      rules: { matchAll: true, rules: [{ field: "playCount", op: "gt", value: "0" }], sort: "mostPlayed", update: "live" },
      platter: true,
    });
    page(saved.id);
    expect(await screen.findByRole("heading", { name: "Played ones" }, SLOW)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add songs to Played ones" })).toBeNull();
  });
});
