/**
 * Lyrics the Bridge writes down for a device that can't (the phone): while
 * it's asked, the lyrics page says the words are being written instead of
 * "No lyrics", and goes back to the plain page after ten minutes.
 */
import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { backend } from "../lib/backend";
import type { MockBackend } from "../lib/mock";
import type { Track } from "../lib/types";
import { NoLyrics as PhoneNoLyrics } from "../phone/LyricsScreen";
import { noteLyricsAsked, startLyricsTrust, useLyricsAsked, WRITING_MS } from "../shell/lyrics";
import { HOME_WRITING_TEXT, NoLyrics as DesktopNoLyrics, WRITING_TEXT } from "../shell/TranscribeOffer";

const mock = backend as MockBackend;
const track = (): Track => mock.fx.tracks[0];

beforeEach(async () => {
  useLyricsAsked.setState({ at: {} });
  mock.lyricsAskedIds.clear();
  await startLyricsTrust();
});

afterEach(() => {
  useLyricsAsked.setState({ at: {} });
  mock.lyricsAskedIds.clear();
});

describe("on the phone", () => {
  it("says the words are being written once the Bridge is asked", async () => {
    const t = track();
    render(<PhoneNoLyrics track={t} />);
    expect(await screen.findByText("No lyrics for this song")).toBeInTheDocument();
    act(() => mock.askBridgeForLyrics([t.id]));
    expect(await screen.findByText(WRITING_TEXT)).toBeInTheDocument();
    expect(screen.getByText(HOME_WRITING_TEXT)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Add lyrics/ })).not.toBeInTheDocument();
  });

  it("knows about an ask sent before the page opened", async () => {
    const t = track();
    mock.lyricsAskedIds.add(t.id);
    render(<PhoneNoLyrics track={t} />);
    expect(await screen.findByText(WRITING_TEXT)).toBeInTheDocument();
  });

  it("goes back to the plain page when ten minutes pass with nothing", async () => {
    const t = track();
    act(() => noteLyricsAsked([t.id], Date.now() - WRITING_MS + 60));
    render(<PhoneNoLyrics track={t} />);
    expect(screen.getByText(WRITING_TEXT)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText("No lyrics for this song")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: /Add lyrics/ })).toBeInTheDocument();
  });

  it("an ask for another song changes nothing here", async () => {
    const t = track();
    render(<PhoneNoLyrics track={t} />);
    act(() => mock.askBridgeForLyrics([mock.fx.tracks[1].id]));
    expect(await screen.findByText("No lyrics for this song")).toBeInTheDocument();
    expect(screen.queryByText(WRITING_TEXT)).not.toBeInTheDocument();
  });
});

describe("on a computer that doesn't write lyrics down itself", () => {
  it("says they're being written down at home", async () => {
    const t = track();
    act(() => noteLyricsAsked([t.id]));
    render(<DesktopNoLyrics track={t} />);
    expect(screen.getByText(WRITING_TEXT)).toBeInTheDocument();
    expect(screen.getByText(HOME_WRITING_TEXT)).toBeInTheDocument();
    expect(screen.getByRole("progressbar", { name: WRITING_TEXT })).toBeInTheDocument();
  });
});
