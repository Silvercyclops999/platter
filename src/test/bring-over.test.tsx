/**
 * Bring in music from another app in the UI: the door in Your
 * Library's + menu and on Home, the three steps, and each step's failure
 * faked: a file Platter doesn't know, a file with nothing usable, zero
 * matches, everything already there, Lidarr unreachable or its key
 * refused, a red safety check, and an album Lidarr can't find. The core's
 * side of each is in src-tauri/src/import/bring_tests.rs.
 */
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { backend } from "../lib/backend";
import type { BringAlbum } from "../lib/importTypes";
import type { MockBackend } from "../lib/mock";
import { MockBring } from "../lib/mock/bring";
import { DEFAULT_SETTINGS } from "../lib/types";
import { BringAlbums, paceLine } from "../pages/BringAlbums";
import { BringPage } from "../pages/BringPage";
import { BringWaiting } from "../pages/BringWaiting";
import { HomeExplore } from "../pages/HomeExplore";
import { resetImportListeners } from "../pages/importShared";
import { createMenu } from "../shell/Sidebar";
import { useRouter } from "../stores/router";
import { loadSettings, useSettings } from "../stores/settings";
import { useToasts } from "../stores/toasts";

const mock = backend as MockBackend;
const SLOW = { timeout: 4000 };

async function settings(patch: Record<string, unknown> = {}) {
  await mock.settingsSet({ ...DEFAULT_SETTINGS, ...patch });
  useSettings.setState({ settings: null });
  await loadSettings();
}

describe("songs taken off in the account", () => {
  it("asks before taking many off, and says what it did", async () => {
    mock.bring.adopt("streaming-account", true);
    mock.bring.leave("Road Trip", 9, 48);
    mock.bring.leave(null, 120, 812);
    render(<BringPage />);
    const list = await screen.findByRole("group", { name: "Road Trip" });
    expect(list.textContent).toContain("9 of the 48 songs in Road Trip were taken off in your account.");
    fireEvent.click(within(list).getByRole("button", { name: "Take them off" }));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Road Trip" })).toBeNull());
    expect(screen.getByText("Took off 9 songs.")).toBeTruthy();
    const liked = screen.getByRole("group", { name: "Liked songs" });
    fireEvent.click(within(liked).getByRole("button", { name: "Keep them" }));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Liked songs" })).toBeNull());
  });

  it("keeps the question when it can't be done", async () => {
    mock.bring.adopt("streaming-account", true);
    mock.bring.leave("Road Trip", 9, 48);
    const real = mock.bringLeaving;
    mock.bringLeaving = () => Promise.reject({ kind: "network", message: "away" });
    render(<BringPage />);
    fireEvent.click(await screen.findByRole("button", { name: "Take them off" }));
    await waitFor(() => expect(useToasts.getState().toasts.length).toBe(1));
    expect(screen.getByRole("group", { name: "Road Trip" })).toBeTruthy();
    mock.bringLeaving = real;
  });
});

beforeEach(async () => {
  mock.bring.reset();
  mock.account.reset();
  mock.importMock.reset();
  mock.lidarr.reset("demo");
  resetImportListeners();
  useToasts.setState({ toasts: [] });
  useRouter.getState().reset({ name: "home" });
  await settings();
});

const toastText = () =>
  useToasts
    .getState()
    .toasts.map((t) => t.message)
    .join("\n");

async function bringFile() {
  render(<BringPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Choose file" }));
  return screen.findByTestId("bring-sentence", undefined, SLOW);
}

function drop(name: string) {
  const file = new File(["x"], name);
  fireEvent.drop(screen.getByTestId("bring-page"), {
    dataTransfer: { files: [file], types: ["Files"] },
  });
}

describe("the door", () => {
  it("is in Your Library's + menu", () => {
    const item = createMenu(null).find((i) => i.label === "Bring in music from another app");
    expect(item).toBeTruthy();
    item!.onSelect?.();
    const { entries, index } = useRouter.getState();
    expect(entries[index].route).toEqual({ name: "bring" });
  });

  it("leads Home's Explore until the first import", async () => {
    const { unmount } = render(<HomeExplore />);
    await userEvent.click(
      await screen.findByRole("button", {
        name: /Bring in music from another app/,
      }),
    );
    expect(useRouter.getState().entries[useRouter.getState().index].route).toEqual({ name: "bring" });
    unmount();
    await settings({ importSources: ["streaming"] });
    render(<HomeExplore />);
    expect(screen.queryByRole("button", { name: /Bring in music from another app/ })).toBeNull();
  });
});

describe("step 1: where from", () => {
  it("offers each app with one line on getting the file", async () => {
    render(<BringPage />);
    const group = await screen.findByRole("group", { name: "Where from" });
    for (const name of ["Spotify", "Apple Music", "YouTube Music", "Last.fm", "Any CSV or M3U"]) {
      expect(within(group).getByRole("button", { name: new RegExp(name) })).toBeTruthy();
    }
    await userEvent.click(within(group).getByRole("button", { name: /Spotify/ }));
    expect(screen.getByRole("button", { name: "Open the request page" })).toBeTruthy();
    expect(screen.getByText(/usually ready in a few days/)).toBeTruthy();
    // The music can come over now, through a connected account.
    expect(await screen.findByTestId("bring-playlists-now")).toHaveTextContent("liked songs, saved albums, playlists and followed artists come over now");
    expect(await screen.findByTestId("account-connect")).toBeTruthy();
    await waitFor(() => expect(useSettings.getState().settings?.importSources).toContain("streaming-account"));
  });

  it("the music comes over once the account is signed in, with no other button", async () => {
    render(<BringPage />);
    const group = await screen.findByRole("group", { name: "Where from" });
    await userEvent.click(within(group).getByRole("button", { name: /Spotify/ }));
    await userEvent.click(await screen.findByRole("button", { name: "Connect" }));
    fireEvent.change(screen.getByRole("textbox", { name: /Client ID/ }), { target: { value: "0123456789abcdef0123456789abcdef" } });
    expect(await screen.findByTestId("bring-sentence", {}, SLOW)).toHaveTextContent("812 of 900 liked songs");
    expect(screen.queryByRole("button", { name: "Bring it over" })).toBeNull();
  });

  it("an account an older Platter read is one press away", async () => {
    await settings({ importSources: ["streaming-account"] });
    mock.account.clientId = "0123456789abcdef0123456789abcdef";
    mock.account.signedIn = true;
    await mock.streamingAccountRead();
    render(<BringPage />);
    const group = await screen.findByRole("group", { name: "Where from" });
    await userEvent.click(within(group).getByRole("button", { name: /Spotify/ }));
    await userEvent.click(await screen.findByRole("button", { name: "Bring it over" }));
    expect(await screen.findByTestId("bring-sentence", {}, SLOW)).toBeTruthy();
  });

  it("refuses a file it doesn't know, in plain words", async () => {
    render(<BringPage />);
    await screen.findByTestId("bring-drop");
    drop("notes.pdf");
    await waitFor(() => expect(toastText()).toMatch(/Platter doesn't know that file/), SLOW);
    expect(screen.queryByTestId("bring-sentence")).toBeNull();
  });

  it("says so when a file has nothing usable", async () => {
    mock.bring.scenario = "empty";
    render(<BringPage />);
    await screen.findByTestId("bring-drop");
    drop("export.csv");
    await waitFor(() => expect(toastText()).toMatch(/no songs, playlists or plays/), SLOW);
  });

  it("asks for one file at a time", async () => {
    render(<BringPage />);
    await screen.findByTestId("bring-drop");
    fireEvent.drop(screen.getByTestId("bring-page"), {
      dataTransfer: {
        files: [new File(["a"], "a.csv"), new File(["b"], "b.csv")],
        types: ["Files"],
      },
    });
    await waitFor(() => expect(toastText()).toMatch(/one file at a time/));
  });
});

describe("step 2: what you already have", () => {
  it("is one sentence, with what went to your server", async () => {
    const sentence = await bringFile();
    expect(sentence).toHaveTextContent("812 of 900 liked songs are already in your library. 39 songs from 12 albums aren't.");
    expect(screen.getByText(/Liked 812 songs and made 3 playlists/)).toBeTruthy();
    // Unsure matches go to a short review list, never blocking.
    expect(screen.getByText(/4 songs might be in your library/)).toBeTruthy();
    const lists = screen.getByRole("list", { name: "Playlists brought over" });
    expect(within(lists).getByRole("button", { name: /Road Trip/ })).toHaveTextContent("41 of 48 here");
    // The file's source is on in Settings for re-imports.
    await waitFor(() => expect(useSettings.getState().settings?.importSources).toContain("streaming"));
  });

  it("zero matches: nothing liked, playlists wait for their first song", async () => {
    mock.bring.scenario = "none";
    const sentence = await bringFile();
    expect(sentence).toHaveTextContent(/^None of the 900 liked songs are in your library yet/);
    expect(screen.queryByText(/^Liked [\d,]+ songs/)).toBeNull();
    expect(screen.getByRole("button", { name: /Road Trip/ })).toHaveTextContent("Made once a song arrives");
  });

  it("everything already there: nothing to get", async () => {
    mock.bring.scenario = "all";
    const sentence = await bringFile();
    expect(sentence).toHaveTextContent("All 900 liked songs are already in your library.");
    expect(screen.queryByRole("heading", { name: "Albums to get" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Get the/ })).toBeNull();
  });

  it("shows a playlist's missing songs greyed under its songs", async () => {
    await mock.bringRead("Downloads/my_data.zip");
    render(<BringWaiting playlistId="mock-bring-1" />);
    const box = await screen.findByTestId("bring-waiting");
    expect(within(box).getByRole("heading", { name: "Not in your library yet" })).toBeTruthy();
    expect(within(box).getAllByRole("listitem").length).toBeGreaterThan(0);
    render(<BringWaiting playlistId="500" />);
    expect(screen.getAllByTestId("bring-waiting")).toHaveLength(1);
  });
});

describe("step 3: get the rest", () => {
  async function getButton() {
    await bringFile();
    return screen.getByRole("button", { name: "Get the 7 albums" });
  }

  it("without Lidarr, opens a two-field setup with the address filled in", async () => {
    await userEvent.click(await getButton());
    const form = screen.getByRole("form");
    expect(within(form).getByLabelText("Address")).toHaveValue("http://10.20.30.40:8686");
    expect(within(form).getByLabelText("API key")).toHaveAttribute("placeholder", "Lidarr: Settings, General, API Key");
  });

  it("says when Lidarr can't be reached", async () => {
    mock.lidarr.reset("unreachable");
    await userEvent.click(await getButton());
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByRole("alert", undefined, SLOW)).toHaveTextContent(/isn't reachable/);
    expect(screen.queryByTestId("bring-progress")).toBeNull();
  });

  it("says when the key is refused", async () => {
    mock.lidarr.reset("badKey");
    await userEvent.click(await getButton());
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByRole("alert", undefined, SLOW)).toHaveTextContent(/didn't accept this API key/);
  });

  it("a red safety check stops it, and says what to change", async () => {
    mock.lidarr.reset("empty");
    await userEvent.click(await getButton());
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    const alert = await screen.findByRole("alert", undefined, SLOW);
    expect(alert).toHaveTextContent(/Lidarr needs a change before Platter asks it for anything/);
    expect(within(alert).getByRole("button", { name: "Open Lidarr settings" })).toBeTruthy();
    expect(screen.queryByTestId("bring-progress")).toBeNull();
  });

  it("set up and checked: asks for them, and an album it can't find stays on the list", async () => {
    mock.lidarr.reset("clear");
    await userEvent.click(await getButton());
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByTestId("bring-progress", undefined, SLOW)).toHaveTextContent("6 albums on the way, 0 here so far.");
    expect(useSettings.getState().settings?.lidarrUrl).toBe("http://10.20.30.40:8686");
    const albums = screen.getByRole("list", { name: "Albums to get" });
    const punisher = within(albums).getByRole("listitem", {
      name: /Punisher by Phoebe Bridgers/,
    });
    expect(punisher).toHaveTextContent("Lidarr couldn't find it");
    // Try again once it's on MusicBrainz.
    mock.bring.notFound.clear();
    await userEvent.click(within(punisher).getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.getByTestId("bring-progress")).toHaveTextContent("7 albums on the way"));
  });

  it("with Lidarr ready it's one button, and arrivals count up", async () => {
    mock.lidarr.reset("ready");
    await settings({ lidarrUrl: "http://10.0.0.5:8686" });
    await userEvent.click(await getButton());
    expect(await screen.findByTestId("bring-progress")).toHaveTextContent("6 albums on the way, 0 here so far.");
    expect(screen.queryByRole("form")).toBeNull();
    mock.bring.arrive("low tide\u001fshoreline");
    mock.emit("library://changed", null);
    await waitFor(() => expect(screen.getByTestId("bring-progress")).toHaveTextContent("6 albums on the way, 1 here so far."));
  });
});

describe("what's here and what isn't", () => {
  const kinds = async () => within(await screen.findByRole("list", { name: "What's in your library" }));
  const line = (l: Awaited<ReturnType<typeof kinds>>, label: string) => l.getByText(label).closest("li")!;

  it("has a line for each kind of music, and leads to the songs that aren't here", async () => {
    await bringFile();
    const l = await kinds();
    expect(line(l, "Liked songs")).toHaveTextContent("812 of 900");
    expect(line(l, "Songs in 3 playlists")).toHaveTextContent("131 of 140");
    expect(line(l, "Saved albums")).toHaveTextContent("17 of 24");
    expect(line(l, "Listening history")).toHaveTextContent("41,200 playsSince March 2016");
    // The account isn't connected, so its artists are still to come.
    await waitFor(() => expect(line(l, "Artists you follow")).toHaveTextContent("Not yetThey come from your connected account. Connect it"));
    await userEvent.click(screen.getByRole("button", { name: "See the songs that aren't here" }));
    expect(useRouter.getState().entries[useRouter.getState().index].route).toEqual({ name: "import", view: "missing" });
  });

  it("names the followed artists it couldn't be sure of, and says where the history comes from", async () => {
    const real = mock.streamingAccountStatus;
    const status = await mock.streamingAccountStatus();
    mock.streamingAccountStatus = async () => ({ ...status, state: "connected", lastRead: 1, moreAccess: false, followed: 4, unmatched: ["Paper Lanterns", "The Quiet Hours"] });
    try {
      mock.bring.adopt("streaming-account", true);
      render(<BringPage />);
      const l = await kinds();
      await waitFor(() => expect(line(l, "Artists you follow")).toHaveTextContent("4 of 6Couldn't be sure who Paper Lanterns and The Quiet Hours are."));
      expect(line(l, "Listening history")).toHaveTextContent("Not yetIt only comes in the data file. Open the request page");
    } finally {
      mock.streamingAccountStatus = real;
    }
  });

  it("asks for another sign-in when the old one can't read the artists", async () => {
    const real = mock.streamingAccountStatus;
    const status = await mock.streamingAccountStatus();
    mock.streamingAccountStatus = async () => ({ ...status, state: "connected", lastRead: 1, moreAccess: true });
    try {
      mock.bring.adopt("streaming-account", true);
      render(<BringPage />);
      const l = await kinds();
      await waitFor(() => expect(line(l, "Artists you follow")).toHaveTextContent("They come once you sign in again."));
    } finally {
      mock.streamingAccountStatus = real;
    }
  });

  it("leaves out what a plain list can never have", async () => {
    mock.bring.adopt("lists", true);
    render(<BringPage />);
    const l = await kinds();
    expect(l.queryByText("Artists you follow")).toBeNull();
    expect(l.queryByText("Listening history")).toBeNull();
  });
});

describe("what the button gets", () => {
  async function ready() {
    mock.lidarr.reset("ready");
    await settings({ lidarrUrl: "http://10.0.0.5:8686" });
    await bringFile();
  }

  it("says how long it takes, and that nothing is asked for yet", async () => {
    await ready();
    expect(screen.getByTestId("bring-pace")).toHaveTextContent("They can all be asked for today. Nothing is asked for until you press Get.");
    expect(paceLine(230, 30)).toBe("About 30 a day, so around 8 days.");
    expect(paceLine(1529, 30)).toBe("About 30 a day, so around 7 weeks.");
  });

  it("leaves the one-song albums for their own button", async () => {
    await ready();
    await userEvent.click(screen.getByRole("button", { name: "Get the 7 albums" }));
    expect(await screen.findByTestId("bring-progress")).toHaveTextContent("6 albums on the way");
    const fold = screen.getByRole("button", { name: /^For one song each/ });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    expect(fold).toHaveTextContent("3");
    await userEvent.click(fold);
    expect(within(screen.getByRole("list", { name: "Albums for one song each" })).getAllByRole("listitem")).toHaveLength(3);
    await userEvent.click(screen.getByRole("button", { name: "Get these 3" }));
    await waitFor(() => expect(screen.getByTestId("bring-progress")).toHaveTextContent("9 albums on the way"));
    expect(screen.queryByRole("button", { name: /^For one song each/ })).toBeNull();
  });

  it("never asks for a left out artist with the rest: a protected one's by hand, a blocked one's not at all", async () => {
    await ready();
    await userEvent.click(screen.getByRole("button", { name: "Get the 7 albums" }));
    await screen.findByTestId("bring-progress");
    await userEvent.click(screen.getByRole("button", { name: /^Left out/ }));
    const out = within(screen.getByRole("list", { name: "Albums left out" }));
    const blocked = out.getByRole("listitem", { name: "Undertow by Glass Harbour, Blocked in Lidarr" });
    expect(within(blocked).queryByRole("button")).toBeNull();
    await userEvent.click(out.getByRole("button", { name: "Get Second Bloom" }));
    await waitFor(() => expect(screen.getByTestId("bring-progress")).toHaveTextContent("7 albums on the way"));
    expect(screen.queryByRole("listitem", { name: /Undertow/ })).toHaveTextContent("Blocked in Lidarr");
  });

  it("says a protected artist's album is here already, and has no Get for it", async () => {
    const reason = "Your library has music from this album already, so it's left alone.";
    const st = MockBring.empty();
    const row = (album: string, why: string | null): BringAlbum => ({
      key: album, artist: "Mira Vale", album, songs: 1, liked: 1, saved: false, group: "protected", state: "missing", reason: why, releaseGroupId: null, thumb: null,
    });
    st.albums = [row("Second Bloom", reason), row("Third Bloom", null)];
    render(<BringAlbums st={st} asking={false} onGet={() => {}} onGetSingles={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: /^Left out/ }));
    const have = screen.getByRole("listitem", { name: "Second Bloom by Mira Vale, Already here" });
    expect(have).toHaveTextContent(reason);
    expect(within(have).queryByRole("button")).toBeNull();
    expect(screen.getByRole("button", { name: "Get Third Bloom" })).toBeEnabled();
  });

  it("sets Lidarr up first, then gets the ones that were asked for", async () => {
    mock.lidarr.reset("clear");
    await bringFile();
    await userEvent.click(screen.getByRole("button", { name: "Get these 3" }));
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByTestId("bring-progress", undefined, SLOW)).toHaveTextContent("3 albums on the way");
    expect(screen.getByRole("button", { name: "Get the 7 albums" })).toBeTruthy();
  });

  it("keeps the list as it was when asking fails", async () => {
    await ready();
    const real = mock.bringGet;
    mock.bringGet = () => Promise.reject({ kind: "network", message: "Lidarr isn't reachable" });
    await userEvent.click(screen.getByRole("button", { name: "Get these 3" }));
    await waitFor(() => expect(toastText()).toMatch(/Couldn't ask for the albums/));
    expect(screen.getByRole("button", { name: "Get these 3" })).toBeEnabled();
    mock.bringGet = real;
  });

  it("lets you try again when Lidarr is set up but asking failed", async () => {
    mock.lidarr.reset("clear");
    await bringFile();
    await userEvent.click(screen.getByRole("button", { name: "Get these 3" }));
    expect(screen.getByLabelText("Address")).toHaveFocus();
    const real = mock.bringGet;
    mock.bringGet = () => Promise.reject({ kind: "network", message: "Platter couldn't check which artists to leave out, so nothing was asked for. Try again in a moment." });
    await userEvent.type(screen.getByLabelText("API key"), "abc123");
    await userEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(toastText()).toMatch(/Try again in a moment/), SLOW);
    mock.bringGet = real;
    await waitFor(() => expect(screen.queryByRole("form")).toBeNull());
    await waitFor(async () => expect((await mock.bringStatus()).lidarr.ready).toBe(true));
    await userEvent.click(screen.getByRole("button", { name: "Get the 7 albums" }));
    expect(await screen.findByTestId("bring-progress")).toHaveTextContent("6 albums on the way");
  });

  it("says nothing about days while Lidarr only practices, or about waiting once asked", async () => {
    await ready();
    await userEvent.click(screen.getByRole("button", { name: "Get these 3" }));
    await waitFor(() => expect(screen.getByTestId("bring-pace")).not.toHaveTextContent("until you press Get"));
    const real = mock.bringStatus;
    const st = await mock.bringStatus();
    mock.bringStatus = async () => ({ ...st, lidarr: { ready: true, practiceUntil: 1_900_000_000 } });
    mock.emit("library://changed", null);
    await waitFor(() => expect(screen.queryByTestId("bring-pace")).toBeNull());
    mock.bringStatus = real;
  });

  it("shows a long list a page at a time", async () => {
    mock.bring.scenario = "many";
    await bringFile();
    const rows = () => within(screen.getByRole("list", { name: "Albums to get" })).getAllByRole("listitem").length;
    expect(rows()).toBe(50);
    await userEvent.click(screen.getByRole("button", { name: "Show 50 more of 180" }));
    expect(rows()).toBe(100);
    expect(screen.getByTestId("bring-pace")).toHaveTextContent("About 30 a day, so around 8 days.");
  });
});
