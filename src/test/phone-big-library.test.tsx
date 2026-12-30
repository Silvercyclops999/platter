/**
 * A big library on the phone: the list and the grid draw only what's near the
 * screen and keep their full height, the A to Z index goes to a letter whose
 * rows aren't drawn, and opening Library again with nothing changed keeps the
 * list it had.
 */
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { LibraryItem } from "../lib/types";
import { usePhoneForm } from "../phone/form";
import { letterStarts } from "../phone/libraryRows";
import { LIB_ROW_PX, PhoneLibrary } from "../phone/pages/Library";
import { VirtualTiles, VIRTUAL_TILES_FROM } from "../phone/VirtualTiles";
import { sameItems, useLibraryView } from "../stores/library";

const COUNT = 2600;
/** Albums "A 0" to "Z 99", a hundred for each letter. */
const albums = (): LibraryItem[] =>
  Array.from({ length: COUNT }, (_, i) => {
    const title = `${String.fromCharCode(65 + Math.floor(i / 100))} ${String(i % 100).padStart(2, "0")}`;
    return { kind: "album", id: `big${i}`, title, sortTitle: title, creator: "Someone", smart: false, addedAt: i, playedAt: null } as LibraryItem;
  });

beforeEach(() => {
  usePhoneForm.setState({ phone: true });
  useLibraryView.setState({ items: null, loadFailed: null, filter: "album", sub: null, sort: "alpha", recents: {} });
  vi.spyOn(backend, "libraryItems").mockImplementation(async () => albums());
});
afterEach(() => {
  vi.restoreAllMocks();
  usePhoneForm.setState({ phone: false });
  useLibraryView.setState({ items: null, filter: "all", sort: "recents" });
  localStorage.clear();
});

const list = () => screen.findByRole("list", { name: "Your library" });
/** The titles drawn now (a cover's printed sleeve says the title too). */
const titles = () => [...document.querySelectorAll(".ph-row__title, .ph-card-tile__title")].map((e) => e.textContent);
const shows = (t: string) => waitFor(() => expect(titles()).toContain(t));
const spacers = (el: HTMLElement) => [...el.querySelectorAll<HTMLElement>('li[aria-hidden="true"]')];

describe("a big library on the phone", () => {
  it("draws only the rows near the screen and keeps the list's height", async () => {
    render(<PhoneLibrary />);
    const ul = await list();
    await shows("A 00");
    const rows = within(ul).getAllByRole("listitem");
    expect(rows.length).toBeLessThan(80);
    expect(rows[0]).toHaveAttribute("aria-setsize", String(COUNT));
    const space = spacers(ul).reduce((n, s) => n + parseFloat(s.style.height), 0);
    expect(space + rows.length * LIB_ROW_PX).toBe(COUNT * LIB_ROW_PX);
  });

  it("the A to Z index goes to a letter that isn't drawn yet", async () => {
    const { container } = render(<PhoneLibrary />);
    await shows("A 00");
    expect(titles()).not.toContain("Q 00");
    const page = container.querySelector<HTMLElement>(".ph-page")!;
    let top = 0;
    Object.defineProperty(page, "scrollTop", { configurable: true, get: () => top, set: (v: number) => (top = v) });
    fireEvent.click(screen.getByRole("button", { name: "Jump to Q" }));
    expect(top).toBe(16 * 100 * LIB_ROW_PX);
    act(() => void fireEvent.scroll(page));
    await shows("Q 00");
    expect(titles()).not.toContain("A 00");
  });

  it("draws the grid the same way", async () => {
    render(<PhoneLibrary />);
    await shows("A 00");
    fireEvent.click(screen.getByRole("button", { name: "Show as a grid" }));
    const ul = await list();
    await shows("A 00");
    const tiles = within(ul).getAllByRole("listitem");
    expect(tiles.length).toBeGreaterThan(5);
    expect(tiles.length).toBeLessThan(60);
    expect(spacers(ul)).toHaveLength(1);
    expect(parseFloat(spacers(ul)[0].style.height)).toBeGreaterThan(COUNT * 50);
  });

  it("reading the library again keeps the list when nothing changed", async () => {
    await useLibraryView.getState().loadItems();
    const first = useLibraryView.getState().items;
    await useLibraryView.getState().loadItems();
    expect(useLibraryView.getState().items).toBe(first);
    vi.spyOn(backend, "libraryItems").mockResolvedValue(albums().map((a, i) => (i === 7 ? { ...a, playedAt: 5 } : a)));
    await useLibraryView.getState().loadItems();
    await waitFor(() => expect(useLibraryView.getState().items).not.toBe(first));
  });
});

describe("the pieces", () => {
  it("a short grid is drawn whole", () => {
    render(<VirtualTiles count={VIRTUAL_TILES_FROM} columns={3} gap={{ row: 1, column: 1 }} className="g" label="Tiles" tileKey={String} renderTile={(i) => <span>t{i}</span>} />);
    expect(screen.getAllByRole("listitem")).toHaveLength(VIRTUAL_TILES_FROM);
  });

  it("letters start at their first row, past the rows pinned on top", () => {
    const rows = [
      { title: "Liked Songs", liked: true, pinned: true },
      { title: "Zebra", pinned: true },
      { title: "99 Rooms", pinned: false },
      { title: "Amber", pinned: false },
      { title: "Ash", pinned: false },
      { title: "Élan", pinned: false },
    ];
    expect([...letterStarts(rows)]).toEqual([
      ["#", 2],
      ["A", 3],
      ["E", 5],
    ]);
  });

  it("tells a changed item, a missing one and a nested change apart", () => {
    const a = [{ kind: "album", id: "1", title: "x", sortTitle: "x", smart: false, quality: { bits: 16 } }] as unknown as LibraryItem[];
    const copy = () => structuredClone(a);
    expect(sameItems(a, copy())).toBe(true);
    expect(sameItems(null, a)).toBe(false);
    expect(sameItems(a, [])).toBe(false);
    const nested = copy() as unknown as { quality: { bits: number } }[];
    nested[0].quality.bits = 24;
    expect(sameItems(a, nested as unknown as LibraryItem[])).toBe(false);
  });
});
