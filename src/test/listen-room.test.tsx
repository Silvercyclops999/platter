/**
 * Listening sessions from the room: the join asks whether you're with the
 * host, a guest in the room hears nothing here and sees what's on, can
 * switch to playing along, and adds songs by searching the host's music.
 */
import { ONLINE_EXTRAS } from "./onlineExtras";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LinkAskDialog } from "../components/LinkAskDialog";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import { MOCK_FRIENDS, MOCK_WEB_INVITE } from "../lib/mock/social";
import { DEFAULT_SETTINGS } from "../lib/types";
import { ListenStrip } from "../shell/ListenStrip";
import { useApp } from "../stores/app";
import { loadSettings, useSettings } from "../stores/settings";
import { openDeepLink } from "../stores/share";
import { listenAlong, resetSocial, startSocial, useSocial } from "../stores/social";
import { useToasts } from "../stores/toasts";

listenAlong.enabled = true;

const mock = backend as MockBackend;
const toasts = () => useToasts.getState().toasts.map((t) => t.message);
const host = MOCK_FRIENDS[1];

beforeEach(async () => {
  mock.social.reset();
  await mock.settingsSet({ ...DEFAULT_SETTINGS, ...ONLINE_EXTRAS });
  useSettings.setState({ settings: null });
  await loadSettings();
  useApp.setState({ auth: { state: "signedIn", username: "listener", needsServerPick: false } });
  useToasts.setState({ toasts: [] });
  resetSocial();
  await startSocial();
});

const ask = () => act(() => openDeepLink({ status: "open", kind: null, id: null, albumId: null, atSeconds: null, join: MOCK_WEB_INVITE }));

describe("joining a listening session", () => {
  it("asks whether you're with the host; in the room nothing plays here and the strip says what's on", async () => {
    const join = vi.spyOn(backend, "listenJoin");
    render(
      <>
        <LinkAskDialog />
        <ListenStrip />
      </>,
    );
    await ask();
    const dialog = await screen.findByRole("dialog", { name: "Join a listening session?" });
    expect(dialog).toHaveTextContent("Are you with them?");
    await userEvent.click(within(dialog).getByRole("button", { name: "Here with them" }));
    await waitFor(() => expect(join).toHaveBeenCalledWith(MOCK_WEB_INVITE, true));
    const strip = await screen.findByRole("region", { name: "Listening session" });
    const now = useSocial.getState().listen.now;
    expect(now?.title).toBeTruthy();
    expect(strip).toHaveTextContent(`on ${host}'s speaker: ${now!.title}`);
    expect(useSocial.getState().listen.room).toBe(true);

    // Moving away from the room: play along here instead.
    await userEvent.click(within(strip).getByRole("button", { name: "Play here too" }));
    await waitFor(() => expect(useSocial.getState().listen.room).toBe(false));
    expect(strip).not.toHaveTextContent("speaker");
    expect(toasts()).toContain("Playing along here");
    await userEvent.click(within(strip).getByRole("button", { name: "I'm in the room" }));
    await waitFor(() => expect(useSocial.getState().listen.room).toBe(true));
  });

  it("somewhere else joins to play along, and Not now joins nothing", async () => {
    const join = vi.spyOn(backend, "listenJoin");
    render(<LinkAskDialog />);
    await ask();
    await userEvent.click(within(await screen.findByRole("dialog", { name: "Join a listening session?" })).getByRole("button", { name: "Not now" }));
    expect(join).not.toHaveBeenCalled();
    await ask();
    await userEvent.click(within(await screen.findByRole("dialog", { name: "Join a listening session?" })).getByRole("button", { name: "Somewhere else" }));
    await waitFor(() => expect(join).toHaveBeenCalledWith(MOCK_WEB_INVITE, false));
    await waitFor(() => expect(useSocial.getState().listen.role).toBe("guest"));
    expect(useSocial.getState().listen.room).toBe(false);
  });
});

describe("adding songs from the host's music", () => {
  it("searches the host's music and adds a song with one tap", async () => {
    render(
      <>
        <LinkAskDialog />
        <ListenStrip />
      </>,
    );
    await ask();
    await userEvent.click(within(await screen.findByRole("dialog", { name: "Join a listening session?" })).getByRole("button", { name: "Here with them" }));
    const strip = await screen.findByRole("region", { name: "Listening session" });
    await userEvent.click(within(strip).getByRole("button", { name: "Add songs" }));
    const dialog = await screen.findByRole("dialog", { name: "Add songs to the session" });
    const box = within(dialog).getByRole("searchbox", { name: `Search ${host}'s music` });
    // One letter isn't a search yet.
    await userEvent.type(box, "a");
    expect(within(dialog).getByRole("button", { name: "Search" })).toBeDisabled();
    await userEvent.clear(box);
    await userEvent.type(box, "zzzz-nothing{Enter}");
    expect(await within(dialog).findByText('No songs match "zzzz-nothing".')).toBeInTheDocument();

    const pick = mock.social.find("the")[0] ?? mock.social.find("e")[0];
    await userEvent.clear(box);
    await userEvent.type(box, `${pick.title}{Enter}`);
    const rows = await within(dialog).findByRole("list", { name: "Songs found" });
    const add = within(rows).getAllByRole("button", { name: `Add ${pick.title}` })[0];
    const before = useSocial.getState().listen.queue.length;
    await userEvent.click(add);
    expect(await within(rows).findAllByRole("button", { name: `${pick.title} added` })).not.toHaveLength(0);
    await waitFor(() => expect(useSocial.getState().listen.queue.length).toBe(before + 1));
    expect(toasts()).toContain("Added to the session's queue");
  });

  it("a song the host can't take comes back off, with the host's words", async () => {
    render(
      <>
        <LinkAskDialog />
        <ListenStrip />
      </>,
    );
    await ask();
    await userEvent.click(within(await screen.findByRole("dialog", { name: "Join a listening session?" })).getByRole("button", { name: "Somewhere else" }));
    const strip = await screen.findByRole("region", { name: "Listening session" });
    await userEvent.click(within(strip).getByRole("button", { name: "Add songs" }));
    const dialog = await screen.findByRole("dialog", { name: "Add songs to the session" });
    const pick = mock.social.find("the")[0] ?? mock.social.find("e")[0];
    await userEvent.type(within(dialog).getByRole("searchbox"), `${pick.title}{Enter}`);
    const rows = await within(dialog).findByRole("list", { name: "Songs found" });
    vi.spyOn(backend, "listenAdd").mockRejectedValueOnce({ kind: "invalid", message: `${host} doesn't have that one.` });
    await userEvent.click(within(rows).getAllByRole("button", { name: `Add ${pick.title}` })[0]);
    await waitFor(() => expect(toasts()).toContain(`${host} doesn't have that one.`));
    expect(within(rows).getAllByRole("button", { name: `Add ${pick.title}` }).length).toBeGreaterThan(0);
  });

  it("a search that can't reach the host says so", async () => {
    render(
      <>
        <LinkAskDialog />
        <ListenStrip />
      </>,
    );
    await ask();
    await userEvent.click(within(await screen.findByRole("dialog", { name: "Join a listening session?" })).getByRole("button", { name: "Somewhere else" }));
    await userEvent.click(within(await screen.findByRole("region", { name: "Listening session" })).getByRole("button", { name: "Add songs" }));
    const dialog = await screen.findByRole("dialog", { name: "Add songs to the session" });
    vi.spyOn(backend, "listenFind").mockRejectedValueOnce({ kind: "network", message: `${host} didn't answer. Try again in a moment.` });
    await userEvent.type(within(dialog).getByRole("searchbox"), "night{Enter}");
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(`${host} didn't answer. Try again in a moment.`);
  });
});
