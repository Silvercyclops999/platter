/**
 * The phone's shelf look: album pages in the cover's colour with the songs
 * by side (A1, A2), now playing as a record on a turntable with its sleeve
 * in the corner, and Home led by the record on the platter with your shelf
 * as spines. One setting turns it all back to the plain pages, and each
 * part falls back quietly when what it reads can't be had.
 */
import { act, render, screen, waitFor, within } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS, type PlayerState, type QueueItem, type Settings, type Track } from "../lib/types";
import { CoverDeck } from "../phone/CoverDeck";
import { usePhoneForm } from "../phone/form";
import { ARM_REST_DEG, armTurnForRadius, tableArm } from "../phone/PlatterTable";
import { PhoneAlbum, sidePlace } from "../phone/pages/Album";
import { PhoneHome } from "../phone/pages/Home";
import { platterLine, spineHeight, spineWear, spineWidth, spinesOf } from "../phone/pages/HomePlatter";
import { phoneRows } from "../phone/phoneSettings";
import shelfCss from "../phone/shelf-look.css?raw";
import { usePlayer } from "../stores/player";
import { loadSettings } from "../stores/settings";

const mock = backend as MockBackend;
const tracks = (): Track[] => mock.fx.tracks;
const item = (t: Track, i: number): QueueItem => ({ itemId: `q${i}`, track: t, source: "context" });

function play(t: Track, status: PlayerState["status"] = "playing") {
  const s: PlayerState = {
    status,
    track: t,
    positionMs: 10_000,
    durationMs: t.durationMs,
    volume: 0.5,
    muted: false,
    shuffle: false,
    shuffledContexts: [],
    repeat: "off",
    queue: { current: item(t, 0), userQueue: [], nextUp: [item(tracks()[1], 1)], history: [], context: { kind: "album", id: t.albumId, title: t.albumTitle } },
  };
  act(() => usePlayer.setState({ state: s, local: s, positionMs: s.positionMs, durationMs: s.durationMs, remote: null }));
}

async function withSettings(patch: Partial<Settings> = {}) {
  await backend.settingsSet({ ...DEFAULT_SETTINGS, ...patch });
  await loadSettings();
}

beforeEach(async () => {
  act(() => usePhoneForm.setState({ phone: true }));
  await withSettings();
});
afterEach(() => {
  vi.restoreAllMocks();
  act(() => usePhoneForm.setState({ phone: false }));
  act(() => usePlayer.setState({ state: null, local: null, positionMs: 0, durationMs: 0 }));
});

describe("a song's place on its side", () => {
  it("is the side's letter and the song's place on it", () => {
    const sides = [
      { label: "A", trackIds: ["a", "b"] },
      { label: "b", trackIds: ["c"] },
      { label: "Bonus", trackIds: ["d"] },
    ];
    expect(sidePlace(sides, "b")).toBe("A2");
    expect(sidePlace(sides, "c")).toBe("B1");
    // A side not named by one letter, or a song on no side, keeps its number.
    expect(sidePlace(sides, "d")).toBeNull();
    expect(sidePlace(sides, "z")).toBeNull();
    expect(sidePlace(null, "a")).toBeNull();
  });
});

describe("the album page", () => {
  it("takes the cover's colour and lists the songs by side", async () => {
    const album = mock.fx.albums[0];
    const { container } = render(<PhoneAlbum id={album.id} />);
    await screen.findByRole("heading", { level: 1, name: album.title }, { timeout: 4000 });
    expect(container.querySelector(".ph-album")).toHaveClass("ph-cover-page");
    expect(await screen.findByRole("heading", { level: 2, name: "Side A" })).toBeInTheDocument();
    const sideA = screen.getByRole("list", { name: "Side A songs" });
    expect(within(sideA).getAllByText(/^A\d+$/).length).toBeGreaterThan(0);
    // The catalogue line has the songs and the length; the old foot line is gone.
    expect(container.querySelector(".ph-album__facts")?.textContent).toMatch(/\d+ songs · /);
    expect(container.querySelector(".ph-foot")).toBeNull();
  });

  it("keeps the songs numbered when the sides can't be read", async () => {
    vi.spyOn(backend, "albumSides").mockRejectedValue(new Error("offline"));
    const album = mock.fx.albums[0];
    render(<PhoneAlbum id={album.id} />);
    await screen.findByRole("heading", { level: 1, name: album.title }, { timeout: 4000 });
    const list = await screen.findByRole("list", { name: "Songs" });
    expect(within(list).queryAllByText(/^[A-Z]\d+$/)).toHaveLength(0);
    expect(screen.queryByRole("heading", { level: 2, name: /^Side / })).toBeNull();
  });

  it("is the plain page with the shelf look off", async () => {
    await withSettings({ phoneShelfLook: false });
    const sides = vi.spyOn(backend, "albumSides");
    const album = mock.fx.albums[0];
    const { container } = render(<PhoneAlbum id={album.id} />);
    await screen.findByRole("heading", { level: 1, name: album.title }, { timeout: 4000 });
    expect(container.querySelector(".ph-album")).not.toHaveClass("ph-cover-page");
    expect(screen.queryByRole("heading", { level: 2, name: /^Side / })).toBeNull();
    expect(sides).not.toHaveBeenCalled();
    // The songs and length stay at the foot, as before.
    expect(container.querySelector(".ph-foot")).not.toBeNull();
    expect(container.querySelector(".ph-album__facts")?.textContent).not.toMatch(/songs/);
  });
});

describe("the turntable's arm", () => {
  it("moves in from the outside of the record to the inside", () => {
    const outer = armTurnForRadius(0.48);
    const inner = armTurnForRadius(0.2);
    expect(outer).toBeGreaterThan(ARM_REST_DEG);
    expect(inner).toBeGreaterThan(outer);
    const side = { durationsMs: [180_000, 180_000, 180_000], current: 0 };
    const start = tableArm(side, 0);
    const end = tableArm({ ...side, current: 2 }, 179_000);
    expect(start).toBeGreaterThan(ARM_REST_DEG);
    expect(end).toBeGreaterThan(start);
  });

  it("sits on its rest when the side isn't known", () => {
    expect(tableArm(null, 30_000)).toBe(ARM_REST_DEG);
    expect(tableArm({ durationsMs: [1000], current: -1 }, 0)).toBe(ARM_REST_DEG);
  });
});

describe("now playing's turntable", () => {
  const deck = (props: Partial<Parameters<typeof CoverDeck>[0]> = {}) => render(<CoverDeck screen={createRef()} onClose={() => {}} {...props} />);

  it("spins the record under the arm while music plays, with the cover as the sleeve", async () => {
    play(tracks()[0]);
    const { getByTestId } = deck();
    expect(getByTestId("np-art")).toHaveClass("is-table");
    const table = getByTestId("np-table");
    expect(table).toHaveAttribute("aria-hidden", "true");
    expect(table.querySelector(".ph-table__record")).toHaveClass("is-spinning");
    expect(table.querySelector(".ph-table__arm")).not.toHaveClass("is-lifted");
    // The record's label is the cover, and the record has no light drawn inside it.
    expect(table.querySelector("svg.record-disc")).not.toBeNull();
    expect(table.querySelector("foreignObject")).toBeNull();
    // The deck still holds the covers, so a swipe still skips.
    expect(getByTestId("np-deck").querySelector(".ph-np__slide--cur .ph-np__cover")).not.toBeNull();
    await waitFor(() => expect(Number(table.querySelector(".ph-table__arm")!.getAttribute("data-turn"))).toBeGreaterThan(ARM_REST_DEG));
  });

  it("stops the record and lifts the arm on pause", () => {
    play(tracks()[0], "paused");
    const { getByTestId } = deck();
    const table = getByTestId("np-table");
    expect(table.querySelector(".ph-table__record")).not.toHaveClass("is-spinning");
    expect(table.querySelector(".ph-table__arm")).toHaveClass("is-lifted");
  });

  it("gives way to the visualizer, and to the big cover with the shelf look off", async () => {
    play(tracks()[0]);
    const vis = deck({ art: "grooves" });
    expect(vis.queryByTestId("np-table")).toBeNull();
    expect(vis.getByTestId("np-art")).not.toHaveClass("is-table");
    vis.unmount();
    await withSettings({ phoneShelfLook: false });
    const plain = deck();
    expect(plain.queryByTestId("np-table")).toBeNull();
  });

  it("turns with one CSS animation that reduced motion stops", () => {
    expect(shelfCss).toMatch(/\.ph-table__record \{[^}]*animation: ph-table-spin 1\.8s linear infinite paused/);
    expect(shelfCss).toMatch(/\.ph-table__record\.is-spinning \{ animation-play-state: running; \}/);
    expect(shelfCss).toMatch(/:root\[data-reduced-motion="true"\] :is\(\.ph-table__record, \.ph-table__mat\) \{ animation: none; \}/);
    expect(shelfCss).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\.ph-table__record, \.ph-table__mat, \.ph-platter__disc \{ animation: none; \}/);
  });
});

describe("Home on the shelf", () => {
  it("leads with the record on the platter and shows your shelf as spines", async () => {
    const { container } = render(<PhoneHome />);
    const hero = await screen.findByTestId("on-the-platter", {}, { timeout: 4000 });
    expect(within(hero).getByRole("button", { name: /Pick up where you left|Play|Pause/ })).toBeInTheDocument();
    expect(within(hero).getByText(/Song \d+ of \d+/)).toBeInTheDocument();
    expect(container.querySelector(".ph-home")).toHaveClass("ph-cover-page");
    const shelf = screen.getByRole("region", { name: "Your shelf" });
    expect(within(shelf).getAllByRole("button").length).toBeGreaterThan(1);
    // The spines stand in for the grid.
    expect(screen.queryByRole("list", { name: "Recent and pinned" })).toBeNull();
  });

  it("still shows the shelf when the record to pick up can't be read", async () => {
    vi.spyOn(backend, "homeRecords").mockRejectedValue(new Error("offline"));
    render(<PhoneHome />);
    expect(await screen.findByRole("region", { name: "Your shelf" }, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByTestId("on-the-platter")).toBeNull();
  });

  it("is the plain grid with the shelf look off", async () => {
    await withSettings({ phoneShelfLook: false });
    const { container } = render(<PhoneHome />);
    expect(await screen.findByRole("list", { name: "Recent and pinned" }, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByTestId("on-the-platter")).toBeNull();
    expect(container.querySelector(".ph-home")).not.toHaveClass("ph-cover-page");
  });

  it("puts Liked Songs first, colours each spine and keeps the heights uneven but steady", () => {
    const spines = spinesOf([{ kind: "album", album: mock.fx.albums[0] }], true);
    expect(spines.map((s) => s.key)).toEqual(["liked", `album:${mock.fx.albums[0].id}`]);
    expect(spines[1].colour).toMatch(/^#|rgb/);
    expect(spineHeight("album:x")).toBe(spineHeight("album:x"));
    for (const k of ["a", "b", "c", "d"]) expect(spineHeight(k)).toBeGreaterThanOrEqual(140);
  });

  it("makes a long record's spine thicker, never under a finger's width, and a much played one worn", () => {
    expect(spineWidth(4)).toBe(44);
    expect(spineWidth(14)).toBeGreaterThan(spineWidth(8));
    expect(spineWidth(80)).toBe(56);
    expect(spineWear(0)).toBe(0);
    expect(spineWear(30)).toBeCloseTo(0.5);
    expect(spineWear(500)).toBe(1);
    const [s] = spinesOf([{ kind: "album", album: { ...mock.fx.albums[0], year: 2010 } }], false);
    expect(s.year).toBe(2010);
  });

  it("says what the record is and where you left it", () => {
    const album = { ...mock.fx.albums[0], year: 2010, format: "album", subformats: [] } as typeof mock.fx.albums[0];
    expect(platterLine({ album, nextTrackId: "t", nextTitle: "Song", nextNumber: 3, total: 12, playedAt: 0 })).toBe("Album · 2010 · Song 3 of 12");
  });
});

describe("the setting", () => {
  it("is on by default, on this phone only, behind More", () => {
    expect(DEFAULT_SETTINGS.phoneShelfLook).toBe(true);
    const row = phoneRows(DEFAULT_SETTINGS).find((r) => r.key === "phoneShelfLook");
    expect(row?.section).toBe("Appearance");
    expect(row?.description).toMatch(/This device only\.$/);
  });
});
