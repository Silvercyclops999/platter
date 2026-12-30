/**
 * Connect your account: the import source that reads playlists from the
 * streaming account. Its Settings block (Client ID, redirect URI, re-check
 * daily, sign out), the card on the import page, and each state the core
 * can report, faked through the mock.
 */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { DEFAULT_SETTINGS } from "../lib/types";
import { CONNECT_PAGE, IMPORT_SOURCES, importSourceName } from "../lib/importStrings";
import { ImportPage } from "../pages/ImportPage";
import { LibraryImportSettings, importMatches } from "../pages/LibraryImportSettings";
import { accountLine, readClientId, unmatchedLine } from "../pages/AccountConnect";
import { resetImportListeners, skippedLine } from "../pages/importShared";
import { loadSettings, useSettings } from "../stores/settings";
import { useToasts } from "../stores/toasts";
import { useRouter } from "../stores/router";

const mock = backend as MockBackend;
const CLIENT = "0123456789abcdef0123456789abcdef";
const toasts = () => useToasts.getState().toasts.map((t) => t.message);

async function setUp(patch: Partial<typeof DEFAULT_SETTINGS>) {
  await mock.settingsSet(patch);
  await loadSettings();
}

const card = () => screen.findByTestId("account-card");
const stateLine = async () => (await card()).querySelector("[data-state]") as HTMLElement;

beforeEach(async () => {
  mock.importMock.reset();
  mock.account.reset();
  mock.bring.reset();
  resetImportListeners();
  await mock.settingsSet({ ...DEFAULT_SETTINGS });
  useSettings.setState({ settings: null });
  await loadSettings();
  useToasts.setState({ toasts: [] });
  useRouter.getState().reset({ name: "home" });
});

describe("the source", () => {
  it("is listed after the account download, with what it brings and can't", () => {
    const ids = IMPORT_SOURCES.map((s) => s.id);
    expect(ids.indexOf("streaming-account")).toBe(ids.indexOf("streaming") + 1);
    const src = IMPORT_SOURCES.find((s) => s.id === "streaming-account")!;
    expect(src.help).toMatch(/Client ID/);
    expect(src.help).toMatch(/needs Premium/);
    expect(src.help).toMatch(/liked songs, saved albums, followed artists/);
    expect(src.note).toMatch(/listening history/);
    expect(importSourceName("streaming-account")).toBe(src.name);
    expect(importMatches("client id")).toBe(true);
  });

  it("says when other people's playlists were left out", () => {
    const none = { privatePlays: 0, podcasts: 0, noMetadata: 0, shortPlays: 0, incompleteRows: 0, unknownFiles: 0, othersPlaylists: 0 };
    expect(skippedLine({ ...none, othersPlaylists: 2 })).toBe("Left out: 2 playlists by other people (the account data zip has them).");
  });
});

describe("Settings", () => {
  const settingsRow = async () => {
    render(<LibraryImportSettings />);
    return waitFor(() => document.querySelector<HTMLElement>('[data-setting="import-streaming-account"]')!);
  };

  it("connects in one step: open the page, copy each value, paste the Client ID", async () => {
    const row = await settingsRow();
    expect(within(row).queryByTestId("account-setup")).toBeNull();
    fireEvent.click(within(row).getByRole("switch"));
    const setup = await screen.findByTestId("account-connect");
    // What it needs, and the other way, before anything is started.
    expect(setup.textContent).toMatch(/needs Spotify Premium/);
    expect(within(setup).getByRole("button", { name: "Ask for the zip instead" })).toBeTruthy();
    expect(within(setup).queryByRole("textbox")).toBeNull();

    fireEvent.click(within(setup).getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(mock.importLinksOpened).toContain(CONNECT_PAGE));
    const values = [...setup.querySelectorAll("dl > div")].map((d) => [d.querySelector("dt")!.textContent, d.querySelector("dd")!.textContent]);
    expect(values).toEqual([
      ["App name", "Platter"],
      ["App description", "Keeps my music player in step with my account"],
      ["Redirect URI", "http://127.0.0.1:8000/callback"],
    ]);
    const written = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText: written }, configurable: true });
    fireEvent.click(within(setup).getByRole("button", { name: "Copy Redirect URI" }));
    await waitFor(() => expect(toasts()).toContain("Redirect URI copied"));

    // Pasted: kept, signed in and read, with nothing else to press.
    fireEvent.change(within(setup).getByRole("textbox", { name: /Client ID/ }), { target: { value: `  ${CLIENT} ` } });
    await waitFor(() => expect(mock.account.signedIn).toBe(true));
    expect(await screen.findByText(/Connected as Sam/)).toBeTruthy();
    await waitFor(() => expect(mock.bring.has("streaming-account")).toBe(true));
    expect(mock.account.clientId).toBe(CLIENT);
    expect(JSON.stringify(useSettings.getState().settings)).not.toContain(CLIENT);
    expect(screen.queryByTestId("account-connect")).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId("account-setup"));
    const recheck = screen.getByRole("switch", { name: "Keep in step" });
    expect(recheck.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(recheck);
    await waitFor(() => expect(useSettings.getState().settings?.streamingRecheck).toBe(false));
  });

  it("reads the Client ID out of whatever was copied, or says what that is", () => {
    const why = (t: string) => {
      const r = readClientId(t);
      return "why" in r ? r.why : r.id;
    };
    expect(why(` ${CLIENT}\n`)).toBe(CLIENT);
    expect(why(`Client ID ${CLIENT}`)).toBe(CLIENT);
    expect(why(`https://developer.example.com/dashboard/${CLIENT}/settings`)).toBe(CLIENT);
    expect(why("https://developer.example.com/dashboard")).toMatch(/page address/);
    expect(why("developer.example.com/dashboard")).toMatch(/page address/);
    expect(why(`Client secret ${CLIENT}`)).toMatch(/Client secret\. Platter never needs it/);
    expect(why(CLIENT.slice(0, 30))).toMatch(/This has 30/);
    expect(why(`${CLIENT}0`)).toMatch(/isn't a Client ID/);
    expect(why(`${CLIENT} ${CLIENT.replace("0", "f")}`)).toMatch(/isn't a Client ID/);
    expect(why("Platter")).toMatch(/This has 7/);
  });

  it("says it under the field, and saves nothing", async () => {
    await setUp({ importSources: ["streaming-account"] });
    const setup = await settingsRow();
    fireEvent.click(await within(setup).findByRole("button", { name: "Connect" }));
    const field = within(setup).getByRole("textbox", { name: /Client ID/ });
    fireEvent.change(field, { target: { value: "https://developer.example.com/dashboard" } });
    expect(within(setup).getByRole("alert").textContent).toMatch(/That's a page address/);
    expect(field.getAttribute("aria-invalid")).toBe("true");
    fireEvent.change(field, { target: { value: "" } });
    expect(within(setup).queryByRole("alert")).toBeNull();
    // Typing it by hand isn't interrupted; leaving it half done is said.
    fireEvent.change(field, { target: { value: "0123" } });
    expect(within(setup).queryByRole("alert")).toBeNull();
    fireEvent.blur(field);
    expect(within(setup).getByRole("alert").textContent).toMatch(/This has 4/);
    expect(mock.account.clientId).toBe("");
  });

  it("a Client ID that couldn't be kept says so and can be pasted again", async () => {
    await setUp({ importSources: ["streaming-account"] });
    const save = vi.spyOn(mock, "streamingAccountClientIdSet").mockRejectedValueOnce({ kind: "keychain", message: "The keychain is locked." });
    const setup = await settingsRow();
    fireEvent.click(await within(setup).findByRole("button", { name: "Connect" }));
    fireEvent.change(within(setup).getByRole("textbox", { name: /Client ID/ }), { target: { value: CLIENT } });
    await waitFor(() => expect(toasts().some((t) => t.includes("Couldn't save the Client ID"))).toBe(true));
    const field = within(setup).getByRole("textbox", { name: /Client ID/ }) as HTMLInputElement;
    await waitFor(() => expect(field.disabled).toBe(false));
    fireEvent.change(field, { target: { value: "" } });
    fireEvent.change(field, { target: { value: CLIENT } });
    await waitFor(() => expect(mock.account.signedIn).toBe(true));
    save.mockRestore();
  });

  it("the wrong ID can be taken away again from the sign-in", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.hold = true;
    const setup = await settingsRow();
    fireEvent.click(await within(setup).findByRole("button", { name: "Connect your account" }));
    expect(await within(setup).findByText(/that was the Client secret/)).toBeTruthy();
    fireEvent.click(within(setup).getByRole("button", { name: "Remove the Client ID" }));
    expect(await within(setup).findByRole("button", { name: "Connect" })).toBeTruthy();
    expect([mock.account.clientId, mock.account.signedIn]).toEqual(["", false]);
  });

  it("signs out from Settings", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    render(<LibraryImportSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));
    expect(await screen.findByRole("button", { name: "Connect your account" })).toBeTruthy();
    expect(mock.account.signedIn).toBe(false);
  });
});

describe("the import page card", () => {
  it("isn't there while the source is off", async () => {
    await setUp({ importSources: ["transfer"] });
    mock.account.clientId = CLIENT;
    render(<ImportPage />);
    await screen.findByText("Nothing imported yet.");
    expect(screen.queryByTestId("account-card")).toBeNull();
  });

  it("not set up: sends you to Settings", async () => {
    await setUp({ importSources: ["streaming-account"] });
    render(<ImportPage />);
    const c = await card();
    expect(within(c).getByText(/Your listening history and other people's playlists can't come this way/)).toBeTruthy();
    await waitFor(async () => expect((await stateLine()).dataset.state).toBe("notSetUp"));
    fireEvent.click(within(c).getByRole("button", { name: "Connect" }));
    expect(useRouter.getState().entries[useRouter.getState().entries.length - 1]?.route).toEqual({ name: "settings", page: "libraryImport" });
  });

  it("signing in, then reading, then the playlists are in the report", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.hold = true;
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Connect your account" }));
    await waitFor(async () => expect((await stateLine()).textContent).toMatch(/Finish signing in in your browser/));
    expect(within(c).getByRole("button", { name: "Stop" })).toBeTruthy();
    mock.account.hold = false;
    act(() => mock.account.finish());
    await waitFor(async () => expect((await stateLine()).textContent).toMatch(/Connected as Sam\. Last read/), { timeout: 3000 });
    // The read went into the import: its report and lists show up.
    const report = await screen.findByTestId("report-streaming-account", {}, { timeout: 3000 });
    expect(report.textContent).toMatch(/playlists by other people/);
    expect(report.textContent).toMatch(/Read from your account/);
    expect(screen.getAllByText("Road Trip").length).toBeGreaterThan(0);
  });

  it("an older sign-in keeps working and offers to bring liked songs too", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    mock.account.moreAccess = true;
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Read now" }));
    await waitFor(async () => expect((await stateLine()).textContent).toMatch(/Last read .*Sign in again to bring your liked songs, saved albums and followed artists too\./));
    fireEvent.click(within(c).getByRole("button", { name: "Sign in again" }));
    await waitFor(() => expect(within(c).queryByRole("button", { name: "Sign in again" })).toBeNull());
    expect((await stateLine()).textContent).not.toMatch(/Sign in again/);
  });

  it("a sign-in can be stopped", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.hold = true;
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Connect your account" }));
    fireEvent.click(await within(c).findByRole("button", { name: "Stop" }));
    expect(await within(c).findByRole("button", { name: "Connect your account" })).toBeTruthy();
    expect(mock.account.signedIn).toBe(false);
  });

  it("refused: says why and offers to try again", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.nextSignIn = "deny";
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Connect your account" }));
    const alert = await within(c).findByRole("alert");
    expect(alert.textContent).toMatch(/didn't allow Platter/);
    expect(within(c).getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("an account the developer app doesn't allow is refused with the fix", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    mock.account.nextRead = "refused";
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Read now" }));
    expect((await within(c).findByRole("alert")).textContent).toMatch(/User Management/);
  });

  it("token expired: asks to sign in again", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    mock.account.nextRead = "expired";
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Read now" }));
    expect((await within(c).findByRole("alert")).textContent).toMatch(/sign-in ran out/);
    expect(within(c).getByRole("button", { name: "Sign in again" })).toBeTruthy();
  });

  it("rate limited: says when, and the read button waits", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    mock.account.nextRead = "rateLimited";
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Read now" }));
    expect((await within(c).findByRole("alert")).textContent).toMatch(/slow down\. Try again after/);
    expect((within(c).getByRole("button", { name: "Read now" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("offline: says so and offers to try again", async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
    mock.account.nextRead = "offline";
    render(<ImportPage />);
    const c = await card();
    fireEvent.click(await within(c).findByRole("button", { name: "Read now" }));
    expect((await within(c).findByRole("alert")).textContent).toMatch(/offline/);
    fireEvent.click(within(c).getByRole("button", { name: "Try again" }));
    await waitFor(async () => expect((await stateLine()).dataset.state).toBe("connected"));
  });
});

describe("kept in step by the server", () => {
  beforeEach(async () => {
    await setUp({ importSources: ["streaming-account"] });
    mock.account.clientId = CLIENT;
    mock.account.signedIn = true;
  });

  it("says so, on the card and in Settings", async () => {
    mock.account.server = { name: "TheServer", keeps: true, silentSince: null };
    render(<ImportPage />);
    await waitFor(async () => expect((await stateLine()).textContent).toMatch(/Your server keeps it in step, so this can be closed\./));
    expect(within(await card()).queryByText(/hasn't been heard from/)).toBeNull();
    cleanup();
    render(<LibraryImportSettings />);
    expect(await screen.findByText(/Your server does it, also with Platter closed\./)).toBeTruthy();
  });

  it("doesn't say so with Keep in step off", async () => {
    mock.account.server = { name: "TheServer", keeps: false, silentSince: null };
    render(<ImportPage />);
    await waitFor(async () => expect((await stateLine()).dataset.state).toBe("connected"));
    expect((await stateLine()).textContent).not.toMatch(/keeps it in step/);
  });

  it("a server quiet for a day is named with the day", async () => {
    mock.account.server = { name: "TheServer", keeps: true, silentSince: new Date(2026, 11, 28, 12).getTime() };
    render(<ImportPage />);
    expect(await within(await card()).findByText(/Your server hasn't been heard from since Dec 28, 2026\. New music in your account waits until it's back on\./)).toBeTruthy();
    expect((await stateLine()).textContent).not.toMatch(/keeps it in step/);
  });

  it("a server that turned it down says why, and what happens instead", async () => {
    mock.account.serverSaid = "Platter Bridge uses a different Plex server than this device.";
    render(<ImportPage />);
    expect(await within(await card()).findByText("Kept in step only while Platter is open here. Platter Bridge uses a different Plex server than this device.")).toBeTruthy();
    cleanup();
    render(<LibraryImportSettings />);
    expect(await screen.findByText(/Platter has to be open for it\./)).toBeTruthy();
  });
});

describe("the state line", () => {
  const base = { redirectUri: "http://127.0.0.1:8000/callback", name: null, message: null, retryAt: null, done: 0, total: 0, lastRead: null, moreAccess: false, followed: 0, unmatched: [] as string[] };
  it("names the followed artists it couldn't be sure of", () => {
    expect(unmatchedLine({ ...base, state: "connected" })).toBeNull();
    expect(unmatchedLine({ ...base, state: "connected", unmatched: ["One", "Two"] })).toMatch(/not followed here: One, Two\. You can/);
    expect(unmatchedLine({ ...base, state: "connected", unmatched: Array.from({ length: 10 }, (_, i) => `A${i}`) })).toMatch(/A7 and 2 more\./);
  });
  it("reads as a sentence for every state", () => {
    expect(accountLine({ ...base, state: "reading", done: 2, total: 5 })).toBe("Reading your account: 2 of 5 playlists.");
    expect(accountLine({ ...base, state: "connected", name: "Sam" })).toBe("Connected as Sam. Your music hasn't been read yet.");
    expect(accountLine({ ...base, state: "signedOut" })).toBe("Not connected.");
    for (const state of ["notSetUp", "signedOut", "signingIn", "connected", "reading", "refused", "expired", "rateLimited", "offline"] as const) {
      const line = accountLine({ ...base, state });
      expect(line.length > 5 && !line.includes(String.fromCharCode(0x2014)), state).toBe(true);
    }
  });
});
