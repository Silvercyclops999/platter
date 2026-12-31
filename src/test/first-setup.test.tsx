/**
 * First setup, from a fresh install to the first song: what each moment
 * says, and each failure faked (a sign-in that runs out, plex.tv out of
 * reach, an account with no server, the server out of reach before the
 * library ever came, the first look at the library).
 */
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { backend } from "../lib/backend";
import { firstRunNote, progressText } from "../lib/firstRun";
import type { MockBackend } from "../lib/mock";
import { demoHealth } from "../lib/mock/health";
import { serverNote, serverOrder, signInStartError } from "../lib/serverList";
import { setupProblemWords } from "../lib/setupProblem";
import type { AuthStatus, ServerInfo, SyncStatus } from "../lib/types";
import { HomePage } from "../pages/HomePage";
import { SetupProblemPage } from "../pages/SetupProblem";
import { PhoneSetupProblem, PhoneSignIn } from "../phone/PhoneSignIn";
import { syncLabel } from "../shell/MainView";
import { useApp } from "../stores/app";

const mock = backend as MockBackend;
const SERVER = { name: "Basement Server", version: "1.42.2" };
const NOW = 1_760_000_000_000;
const never: SyncStatus = { phase: "idle", done: 0, total: 0, lastSyncAt: null };
/** Home with nothing in it: every list the core sends, empty. */
async function emptyHome() {
  const real = (await mock.home()) as unknown as Record<string, unknown>;
  return Object.fromEntries(Object.entries(real).map(([k, v]) => [k, Array.isArray(v) ? [] : v])) as never;
}
const signedIn = (extra: Partial<AuthStatus> = {}): AuthStatus => ({ state: "signedIn", username: "listener", needsServerPick: false, ...extra });

afterEach(() => {
  act(() => useApp.setState({ sync: null }));
});

describe("the first look at the library", () => {
  it("says the music is on its way, with the count, instead of 'No music yet'", () => {
    const n = firstRunNote({ phase: "albums", done: 120, total: 3000, lastSyncAt: null }, demoHealth("local", SERVER, NOW), "computer")!;
    expect(n.kind).toBe("arriving");
    expect(n.title).toBe("Getting your music");
    expect(n.text).toContain("From Basement Server.");
    expect(progressText(n.progress!)).toBe("120 of 3,000 albums");
    expect(n.retry).toBe(false);
    expect(firstRunNote({ phase: "tracks", done: 5, total: 9, lastSyncAt: null }, demoHealth("local", SERVER, NOW), "phone")!.progress!.what).toBe("songs");
  });

  it("before the first count arrives, still says it's coming, and Try again starts the sync if it stopped", () => {
    const n = firstRunNote(never, demoHealth("local", SERVER, NOW), "computer")!;
    expect(n.title).toBe("Getting your music");
    expect(n.progress).toBeUndefined();
    expect(n.retry && n.resync).toBe(true);
  });

  it("a library that synced before never gets the setup screen, only a banner", async () => {
    act(() => mock.setSync({ ...never, lastSyncAt: 1 }));
    act(() => mock.setAuth(signedIn({ problem: "noServers" })));
    render(<App />);
    expect(await screen.findByRole("navigation")).toBeInTheDocument();
    expect(screen.queryByTestId("setup-problem")).toBeNull();
    act(() => mock.setAuth(signedIn({ server: { machineId: "mock-machine-01", name: "Basement Server", owned: true, online: true } })));
  });

  it("is gone once the library has synced once", () => {
    expect(firstRunNote({ ...never, lastSyncAt: 1 }, demoHealth("offline", SERVER, NOW), "computer")).toBeNull();
    expect(firstRunNote(null, demoHealth("local", SERVER, NOW), "computer")).toBeNull();
  });

  it("the server out of reach: names it, says what to check, offers Try again", () => {
    const n = firstRunNote(never, demoHealth("offline", SERVER, NOW), "phone")!;
    expect(n.kind).toBe("unreachable");
    expect(n.title).toBe("Can't reach Basement Server");
    expect(n.steps[0]).toBe("Check that the computer running Plex is on, and that Plex is running on it.");
    expect(n.steps[1]).toContain("turn on Remote Access so this phone can reach it");
    expect(n.retry).toBe(true);
  });

  it("each other cause says its own thing", () => {
    const f = (d: Parameters<typeof demoHealth>[0]) => firstRunNote(never, demoHealth(d, SERVER, NOW), "computer")!;
    expect(f("noInternet").title).toBe("This computer is offline");
    expect(f("noInternet").retry).toBe(false);
    expect(f("starting").title).toBe("Basement Server is starting");
    expect(f("filesUnavailable").title).toBe("Your music files aren't available");
    expect(f("noMusicLibrary").title).toBe("Basement Server has no music library");
    expect(f("noMusicLibrary").steps[0]).toContain("add a library, choose Music");
    expect(f("goneOffline").title).toBe("You chose Go offline");
  });

  it("Home shows it while the first sync runs, and the music once it's done", async () => {
    act(() => useApp.setState({ sync: { phase: "albums", done: 40, total: 400, lastSyncAt: null }, health: demoHealth("local", SERVER, NOW) }));
    const empty = await emptyHome();
    const lib = vi.spyOn(mock, "home").mockResolvedValue(empty);
    render(<HomePage />);
    const note = await screen.findByTestId("first-run");
    expect(note).toHaveAttribute("data-kind", "arriving");
    expect(note).toHaveTextContent("40 of 400 albums");
    expect(screen.queryByText("No music yet")).toBeNull();
    lib.mockRestore();
  });

  it("Try again asks the core to look for the server now", async () => {
    act(() => useApp.setState({ sync: never, health: demoHealth("offline", SERVER, NOW) }));
    const empty = await emptyHome();
    const lib = vi.spyOn(mock, "home").mockResolvedValue(empty);
    const check = vi.spyOn(mock, "serverCheckNow");
    // A first run: nothing kept on this computer yet.
    const cached = vi.spyOn(mock, "cachedLibrary").mockResolvedValue({ albums: [], artistIds: [], playlistIds: [] });
    const user = userEvent.setup();
    render(<HomePage />);
    await screen.findByText("Can't reach Basement Server");
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(check).toHaveBeenCalledTimes(1);
    lib.mockRestore();
    check.mockRestore();
    cached.mockRestore();
  });

  it("the sync pill reads plainly", () => {
    expect(syncLabel({ phase: "incremental", done: 3, total: 340 })).toBe("Checking for new music…");
    expect(syncLabel({ phase: "tracks", done: 1200, total: 15000 })).toBe("Getting your music… 1,200 of 15,000 songs");
    expect(syncLabel({ phase: "idle", done: 0, total: 0 })).toBeNull();
  });
});

describe("signing in", () => {
  it("plex.tv out of reach when starting is said plainly", () => {
    expect(signInStartError({ kind: "network", message: "error sending request for url (https://plex.tv/api/v2/pins)" })).toBe(
      "Platter couldn't reach plex.tv. Check that you're online, then try again.",
    );
    expect(signInStartError(undefined)).toContain("couldn't reach plex.tv");
  });

  it("a sign-in that ran out shows on the sign-in screen itself", async () => {
    act(() =>
      useApp.setState({
        auth: { state: "signedOut", needsServerPick: false, signInError: "The sign-in took too long, so plex.tv closed it. Press Sign in with Plex to start again." },
      }),
    );
    render(<PhoneSignIn />);
    expect(await screen.findByRole("alert")).toHaveTextContent("The sign-in took too long");
  });

  it("a browser that wouldn't open says to open the link by hand", async () => {
    const start = vi.spyOn(mock, "authStart").mockResolvedValue({ code: "K7QX", authUrl: "https://app.plex.tv/auth#?code=K7QX", expiresAt: 0, opened: false });
    act(() => useApp.setState({ auth: { state: "signedOut", needsServerPick: false } }));
    const user = userEvent.setup();
    render(<PhoneSignIn />);
    await user.click(screen.getByRole("button", { name: "Sign in with Plex" }));
    expect(await screen.findByText(/couldn't open your browser/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy the sign-in link" })).toBeInTheDocument();
    start.mockRestore();
    await act(() => mock.authCancel());
  });
});

describe("choosing a server", () => {
  const srv = (o: Partial<ServerInfo>): ServerInfo => ({ machineId: o.name ?? "x", name: "x", owned: false, online: true, ...o });

  it("offers the online ones with music first, and says whose each is", () => {
    const list = serverOrder([
      srv({ name: "Off", online: false, owned: true }),
      srv({ name: "Films", owned: true, hasMusic: false }),
      srv({ name: "Friend", hasMusic: true }),
      srv({ name: "Mine", owned: true, hasMusic: true }),
    ]);
    expect(list.map((s) => s.name)).toEqual(["Mine", "Friend", "Films", "Off"]);
    expect(serverNote(list[0])).toBe("Your server, has music");
    expect(serverNote(list[1])).toBe("Shared with you, has music");
    expect(serverNote(list[2])).toBe("Your server, no music library");
    expect(serverNote(list[3])).toBe("Your server, offline right now");
  });
});

describe("signed in with nothing to connect to", () => {
  it("an account with no server says so and what to do", async () => {
    act(() => useApp.setState({ auth: signedIn({ problem: "noServers" }) }));
    render(<SetupProblemPage />);
    expect(screen.getByRole("heading", { name: "No music server on this account" })).toBeInTheDocument();
    expect(screen.getByText(/Ask them to share their Plex music library with listener/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Use another Plex account" })).toBeInTheDocument();
  });

  it("the words for each problem", () => {
    expect(setupProblemWords("noServerList", null, "phone").lead).toBe(
      "You're signed in, but plex.tv didn't answer, so Platter doesn't know your servers yet. Check that this phone is online.",
    );
    expect(setupProblemWords("noServers", "sam", "computer").steps).toHaveLength(2);
  });

  it("plex.tv not answering: Try again connects once it does", async () => {
    act(() => mock.setSync(never));
    act(() => mock.setAuth(signedIn({ problem: "noServerList" })));
    const user = userEvent.setup();
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Couldn't get your servers" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    // The mock's plex.tv answers this time: the library opens.
    await waitFor(() => expect(screen.queryByTestId("setup-problem")).toBeNull(), { timeout: 3000 });
    expect(await screen.findByRole("navigation")).toBeInTheDocument();
  });

  it("looks again by itself every half a minute on the phone too", async () => {
    vi.useFakeTimers();
    const check = vi.spyOn(mock, "serverCheckNow").mockResolvedValue();
    act(() => useApp.setState({ auth: signedIn({ problem: "noServers" }) }));
    render(<PhoneSetupProblem />);
    expect(screen.getByTestId("setup-problem")).toHaveAttribute("data-problem", "noServers");
    act(() => vi.advanceTimersByTime(30_000));
    expect(check).toHaveBeenCalledTimes(1);
    act(() => vi.advanceTimersByTime(30_000));
    expect(check).toHaveBeenCalledTimes(2);
    check.mockRestore();
    vi.useRealTimers();
  });
});
