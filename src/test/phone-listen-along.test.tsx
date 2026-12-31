/**
 * Listening sessions on the phone: starting one from Where music plays
 * opens the session sheet with a big QR code and Share, the host sees who
 * joins and removes them, a guest who joined from the room sees what's on
 * the host's speaker and can switch to playing along, everyone adds songs
 * from the host's music, and Leave or End closes it.
 */
import { ONLINE_EXTRAS } from "./onlineExtras";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { MOCK_FRIENDS, MOCK_WEB_INVITE } from "../lib/mock/social";
import { DEFAULT_SETTINGS, type ListenNow } from "../lib/types";
import { SessionBar, nowAt, sessionLine } from "../phone/SessionSheet";
import { SheetHost } from "../phone/Sheets";
import { usePhoneForm } from "../phone/form";
import { phone, usePhoneUi } from "../phone/phoneUi";
import { useApp } from "../stores/app";
import { loadSettings, useSettings } from "../stores/settings";
import { joinSession, listenAlong, resetSocial, startSocial, useSocial } from "../stores/social";
import { useToasts } from "../stores/toasts";
import phoneShellSource from "../phone/PhoneShell.tsx?raw";

listenAlong.enabled = true;

const mock = backend as MockBackend;
const toasts = () => useToasts.getState().toasts.map((t) => t.message);
const host = MOCK_FRIENDS[1];

beforeEach(async () => {
  usePhoneForm.setState({ phone: true });
  usePhoneUi.setState({ tab: "home", nowPlaying: false, lyrics: false, sheets: [] });
  mock.social.reset();
  await mock.settingsSet({ ...DEFAULT_SETTINGS, ...ONLINE_EXTRAS });
  useSettings.setState({ settings: null });
  await loadSettings();
  useApp.setState({ auth: { state: "signedIn", username: "listener", needsServerPick: false } });
  useToasts.setState({ toasts: [] });
  resetSocial();
  await startSocial();
});

afterEach(() => {
  usePhoneForm.setState({ phone: false });
  vi.restoreAllMocks();
});

const shell = () =>
  render(
    <>
      <SessionBar />
      <SheetHost />
    </>,
  );

describe("hosting on the phone", () => {
  it("starts from Where music plays, shows a big code with Share, sees who joins, removes them and ends it", async () => {
    const shared: ShareData[] = [];
    Object.defineProperty(navigator, "share", { value: (d: ShareData) => (shared.push(d), Promise.resolve()), configurable: true });
    shell();
    act(() => phone.push({ kind: "device" }));
    await userEvent.click(await screen.findByRole("button", { name: /Start a listening session/ }));
    // The session sheet opens on its own, over Where music plays.
    const sheet = await screen.findByRole("dialog", { name: "Your listening session" });
    expect(within(sheet).getByRole("img", { name: "QR code for the invite link" })).toBeInTheDocument();
    expect(sheet).toHaveTextContent("Anyone with it can join until it runs out in 24 hours");
    await userEvent.click(within(sheet).getByRole("button", { name: "Share" }));
    expect(shared[0]?.url).toBe(MOCK_WEB_INVITE);
    expect(screen.getByRole("button", { name: "Waiting for people to join. Open the listening session" })).toBeInTheDocument();

    act(() => {
      mock.social.guestJoins("Robin", true);
      mock.social.guestJoins("Casey");
    });
    await waitFor(() => expect(within(sheet).getByRole("list", { name: "People in the session" })).toHaveTextContent("Robin"));
    const people = within(sheet).getByRole("list", { name: "People in the session" });
    expect(people).toHaveTextContent("in the room");
    expect(screen.getByRole("button", { name: "Robin and Casey listening along. Open the listening session" })).toBeInTheDocument();
    await userEvent.click(within(people).getByRole("button", { name: "Remove Casey" }));
    await userEvent.click(within(within(people).getByRole("group", { name: "Remove Casey from the session?" })).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(people).not.toHaveTextContent("Casey"));
    expect(toasts()).toContain("Casey was removed from the session");

    await userEvent.click(within(sheet).getByRole("button", { name: "End session" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Your listening session" })).toBeNull());
    expect(screen.queryByRole("button", { name: /Open the listening session/ })).toBeNull();
    expect(toasts()).toContain("Listening session ended");
  });

  it("without a share sheet, Copy link is the main button", async () => {
    Object.defineProperty(navigator, "share", { value: undefined, configurable: true });
    const copied: string[] = [];
    Object.defineProperty(navigator, "clipboard", { value: { writeText: (t: string) => (copied.push(t), Promise.resolve()) }, configurable: true });
    shell();
    await act(async () => {
      await mock.listenStart();
      await useSocial.setState({ listen: mock.social.listenState(), inviteOpen: true });
    });
    const sheet = await screen.findByRole("dialog", { name: "Your listening session" });
    expect(within(sheet).queryByRole("button", { name: "Share" })).toBeNull();
    await userEvent.click(within(sheet).getByRole("button", { name: "Copy link" }));
    expect(copied).toEqual([MOCK_WEB_INVITE]);
  });
});

describe("a guest on the phone", () => {
  it("in the room: sees what's on the host's speaker, can play along here instead, and adds songs", async () => {
    shell();
    await act(() => joinSession(MOCK_WEB_INVITE, backend, true));
    const bar = await screen.findByRole("button", { name: /Open the listening session/ });
    expect(bar).toHaveTextContent(`On ${host}'s speaker: `);
    await userEvent.click(bar);
    const sheet = await screen.findByRole("dialog", { name: `${host}'s listening session` });
    const now = useSocial.getState().listen.now!;
    expect(sheet).toHaveTextContent(`On ${host}'s speaker`);
    expect(sheet).toHaveTextContent(now.title!);
    expect(within(sheet).getByRole("button", { name: "Pause" })).toBeInTheDocument();
    const next = within(sheet).getByRole("list", { name: "Up next in the session" });
    expect(next).toHaveTextContent(`added by ${MOCK_FRIENDS[2]}`);

    const room = within(sheet).getByRole("switch", { name: `I'm in the room with ${host}` });
    expect(room).toHaveAttribute("aria-checked", "true");
    await userEvent.click(room);
    await waitFor(() => expect(useSocial.getState().listen.room).toBe(false));
    expect(sheet).not.toHaveTextContent(`On ${host}'s speaker`);

    await userEvent.click(within(sheet).getByRole("button", { name: `Search ${host}'s music` }));
    const pick = mock.social.find("the")[0] ?? mock.social.find("e")[0];
    await userEvent.type(within(sheet).getByRole("searchbox", { name: `Search ${host}'s music` }), `${pick.title}{Enter}`);
    const rows = await within(sheet).findByRole("list", { name: "Songs found" });
    await userEvent.click(within(rows).getAllByRole("button", { name: `Add ${pick.title}` })[0]);
    await waitFor(() => expect(toasts()).toContain("Added to the session's queue"));

    await userEvent.click(within(sheet).getByRole("button", { name: "Leave" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(toasts()).toContain("You left the listening session");
  });

  it("when the host only lets others add songs, the room view says so instead of showing controls", async () => {
    mock.social.setHostControl(false);
    shell();
    await act(() => joinSession(MOCK_WEB_INVITE, backend, true));
    act(() => phone.push({ kind: "session" }));
    const sheet = await screen.findByRole("dialog", { name: `${host}'s listening session` });
    expect(within(sheet).queryByRole("button", { name: "Pause" })).toBeNull();
    expect(sheet).toHaveTextContent(`${host} only lets others add songs.`);
  });

  it("a host who goes away is said so, with one way out", async () => {
    shell();
    await act(() => joinSession(MOCK_WEB_INVITE, backend, false));
    act(() => mock.social.hostGone());
    const bar = await screen.findByRole("button", { name: new RegExp(`${host} stopped answering`) });
    await userEvent.click(bar);
    const sheet = await screen.findByRole("dialog", { name: `${host}'s listening session` });
    expect(within(sheet).queryByRole("button", { name: "Leave" })).toBeNull();
    await userEvent.click(within(sheet).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

describe("what's on the host's speaker", () => {
  const n: ListenNow = { trackId: "t", title: "A", artist: "B", unreleased: false, positionMs: 10_000, at: 1_000, durationMs: 60_000, playing: true };
  it("moves on with the clock while playing, stops when paused, never past the end", () => {
    expect(nowAt(n, 4_000)).toBe(13_000);
    expect(nowAt({ ...n, playing: false }, 4_000)).toBe(10_000);
    expect(nowAt(n, 1_000_000)).toBe(60_000);
    expect(nowAt(n, 0)).toBe(10_000);
  });
  it("the bar's line for each state", () => {
    const base = mock.social.listenState();
    expect(sessionLine({ ...base, role: "guest", hostName: "Sam", status: "live", room: true, now: n })).toBe("On Sam's speaker: A");
    expect(sessionLine({ ...base, role: "guest", hostName: "Sam", status: "live", room: false })).toBe("Listening along with Sam");
    expect(sessionLine({ ...base, role: "guest", hostName: "Sam", status: "ended" })).toBe("Sam ended the session");
  });
});

describe("the phone follows sessions without the computer's shell", () => {
  it("subscribes to session changes itself, so people joining show up", () => {
    expect(phoneShellSource).toMatch(/startSocial\(\)/);
  });
});
