/**
 * Speed on this device: album pages time how long they take to show their
 * songs from the tap that opened them, the Settings row says it in words,
 * and nothing shows before there's a time to show.
 */
import { render, screen, waitFor } from "@testing-library/react";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { openStart, resetAppOpenForTests, skipAppOpenSpeed } from "../lib/useOpenSpeed";
import { DEFAULT_SETTINGS } from "../lib/types";
import { AlbumPage } from "../pages/AlbumPage";
import { HomePage } from "../pages/HomePage";
import { SettingsPage } from "../pages/SettingsPage";
import { seconds, slowText, speedText } from "../pages/SpeedSettings";
import { PhoneAlbum } from "../phone/pages/Album";
import { PhoneHome } from "../phone/pages/Home";
import { connectApp } from "../stores/app";
import { nav } from "../stores/router";
import { loadSettings } from "../stores/settings";

const mock = backend as MockBackend;

let disconnect: () => void;
beforeAll(() => {
  disconnect = connectApp(mock);
});
afterAll(() => disconnect());

beforeEach(async () => {
  vi.restoreAllMocks();
  mock.speed.reset();
  await backend.settingsSet({ ...DEFAULT_SETTINGS });
  await loadSettings();
});

async function anAlbum(): Promise<string> {
  const { items } = await backend.albums({ sort: "name", offset: 0, limit: 1 });
  return items[0].id;
}

describe("the words", () => {
  it("rounds to a tenth of a second, and whole seconds past ten", () => {
    expect(seconds(420)).toBe("0.4 s");
    expect(seconds(1180)).toBe("1.2 s");
    expect(seconds(1000)).toBe("1.0 s");
    expect(seconds(12_400)).toBe("12 s");
  });

  it("says all, one, or nothing", () => {
    const line = { typicalMs: 450, slowMs: 1180, count: 20 };
    const quick = { typicalMs: 150, slowMs: 210, count: 8 };
    expect(speedText({ firstSound: line, albumOpen: quick, appOpen: line })).toBe("Platter opens in about 0.5 s, songs start in 0.5 s and albums open in 0.2 s.");
    expect(slowText({ firstSound: line, albumOpen: quick, appOpen: line })).toBe("One time in ten, Platter opens in over 1.2 s, songs start in 1.2 s and albums open in 0.2 s.");
    expect(speedText({ firstSound: null, albumOpen: quick, appOpen: null })).toBe("Albums open in about 0.2 s.");
    expect(slowText({ firstSound: null, albumOpen: quick, appOpen: null })).toBe("One time in ten, albums open in over 0.2 s.");
    expect(speedText({ firstSound: null, albumOpen: null, appOpen: null })).toBeNull();
    expect(speedText(null)).toBeNull();
  });
});

describe("timing an album opening", () => {
  it("counts from the tap when the page opened right after it", () => {
    expect(openStart(1_000, 900)).toBe(900);
    // A tap long ago (a window restored at start) didn't open this page.
    expect(openStart(20_000, 900)).toBe(20_000);
    expect(openStart(1_000, -Infinity)).toBe(1_000);
  });

  it("the desktop album page reports once its songs show", async () => {
    const id = await anAlbum();
    const mark = vi.spyOn(backend, "speedMark");
    nav.go({ name: "album", id });
    render(<AlbumPage id={id} />);
    await screen.findByRole("heading", { level: 1 });
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(1));
    const [kind, ms] = mark.mock.calls[0];
    expect(kind).toBe("albumOpen");
    expect(ms).toBeGreaterThanOrEqual(0);
    expect(ms).toBeLessThan(5_000);
  });

  it("the phone album page reports too, and only once", async () => {
    const id = await anAlbum();
    const mark = vi.spyOn(backend, "speedMark");
    const { rerender } = render(<PhoneAlbum id={id} />);
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(1));
    rerender(<PhoneAlbum id={id} />);
    await new Promise((r) => setTimeout(r, 50));
    expect(mark).toHaveBeenCalledTimes(1);
    expect(mark.mock.calls[0][0]).toBe("albumOpen");
  });

  it("a failed report changes nothing on the page", async () => {
    const id = await anAlbum();
    vi.spyOn(backend, "speedMark").mockRejectedValue({ kind: "internal", message: "no" });
    render(<AlbumPage id={id} />);
    expect(await screen.findByRole("heading", { level: 1 })).toBeInTheDocument();
  });
});

describe("timing the app opening", () => {
  const opens = (mark: { mock: { calls: unknown[][] } }) => mark.mock.calls.filter(([k]) => k === "appOpen");

  it("counts when Home first shows, on both, and only the first time", async () => {
    for (const Home of [HomePage, PhoneHome]) {
      resetAppOpenForTests();
      const mark = vi.spyOn(backend, "speedMark");
      mark.mockClear();
      const first = render(<Home />);
      await waitFor(() => expect(opens(mark)).toHaveLength(1));
      first.unmount();
      const again = render(<Home />);
      await new Promise((r) => setTimeout(r, 80));
      expect(opens(mark)).toHaveLength(1);
      again.unmount();
    }
  });

  it.each([
    ["the app opened out of sight", () => resetAppOpenForTests(true)],
    ["signing in came first", () => (resetAppOpenForTests(), skipAppOpenSpeed())],
  ])("says nothing when %s", async (_, start) => {
    start();
    const mark = vi.spyOn(backend, "speedMark");
    render(<PhoneHome />);
    await screen.findByRole("group", { name: "Show" });
    await new Promise((r) => setTimeout(r, 80));
    expect(opens(mark)).toHaveLength(0);
  });
});

describe("Settings", () => {
  it("shows Speed on this device once there are times", async () => {
    render(<SettingsPage />);
    expect(await screen.findByText("Speed on this device")).toBeInTheDocument();
    expect(screen.getByText("Platter opens in about 0.8 s, songs start in 0.5 s and albums open in 0.2 s.")).toBeInTheDocument();
  });

  it("leaves the row out before there are any", async () => {
    vi.spyOn(backend, "speedReport").mockResolvedValue({ firstSound: null, albumOpen: null, appOpen: null });
    render(<SettingsPage />);
    await screen.findAllByRole("heading");
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.queryByText("Speed on this device")).toBeNull();
  });

  it("the mock keeps the last fifty album times and won't take a first sound", async () => {
    const m = mock.speed;
    for (let i = 0; i < 60; i++) m.mark("albumOpen", 100);
    expect(m.times.albumOpen).toHaveLength(50);
    expect(() => m.mark("firstSound", 100)).toThrow();
  });
});
