import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { JoinPage } from "../join/JoinPage";
import * as P from "../join/protocol";
import { FakeHost, FakeRelay } from "./joinFakes";
import { JoinSession, type Store, type Timing } from "../join/session";

const FAST: Timing = { answerMs: 2000, hostGoneMs: 60_000, pingMs: 60_000, retryMs: 50 };

function memoryStore(): Store & { m: Map<string, string> } {
  const m = new Map<string, string>();
  return { m, get: (k) => m.get(k) ?? null, set: (k, v) => void m.set(k, v), remove: (k) => void m.delete(k) };
}

describe("joining from the web page", () => {
  it("joins in the room, follows the song, searches the host's music, adds and leaves", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const store = memoryStore();
    const s = new JoinSession(P.parseToken(host.link)!, relay, FAST, store);
    await s.join("Robin");
    await waitFor(() => expect(s.snapshot.now?.title).toBe("Night Drive"));
    const v = s.snapshot;
    expect(v.phase).toBe("live");
    expect(v.hostName).toBe("Sam");
    expect(v.people.map((p) => [p.name, p.me])).toEqual([
      ["Sam", false],
      ["Robin", true],
    ]);
    expect(v.now!.positionMs).toBeGreaterThanOrEqual(30_000);
    // Search, then add the first: it shows in up next with Robin's name.
    const hits = await s.find("tidal");
    expect(hits.map((h) => h.k)).toEqual(["t1", "t2"]);
    await s.add(hits[0]);
    await waitFor(() => expect(s.snapshot.queue).toEqual([{ key: "t1", title: "Tidal Wave", artist: "The Band", by: "Robin" }]));
    // A song the host doesn't have: said so.
    await s.add({ k: "zz", s: { n: "Not Here" } });
    await waitFor(() => expect(s.snapshot.error).toBe("Sam doesn't have that one."));
    // Pause for everyone.
    await s.control("pause");
    await waitFor(() => expect(s.snapshot.now?.playing).toBe(false));
    // Add-only: the page says so without asking.
    host.ctl = false;
    await host.state();
    await waitFor(() => expect(s.snapshot.canControl).toBe(false));
    await s.control("play");
    expect(s.snapshot.error).toBe("Sam only lets others add songs.");
    // A reload picks up the same place in the session.
    expect(store.m.size).toBe(1);
    const again = new JoinSession(P.parseToken(host.link)!, relay, FAST, store);
    expect(again.resume()).toBe(true);
    await waitFor(() => expect(again.snapshot.now?.title).toBe("Night Drive"));
    expect(host.guests).toHaveLength(1);
    // Leaving: off the host's list, and this tab forgets it.
    await again.leave();
    await waitFor(() => expect(host.guests).toHaveLength(0));
    expect(store.m.size).toBe(0);
    // Nothing went out unsealed.
    for (const m of relay.published) expect(m.body).toMatch(/^1\.[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)?$/);
  });

  it("says when the host doesn't answer, the session ends, or the link ran out", async () => {
    const relay = new FakeRelay();
    const token: P.Token = { session: P.random(16), secret: P.random(16), expires: Math.floor(Date.now() / 1000) + 3600, relay: null };
    const s = new JoinSession(token, relay, { ...FAST, answerMs: 50 }, memoryStore());
    await s.join("Robin");
    expect(s.snapshot.phase).toBe("ready");
    expect(s.snapshot.error).toMatch(/No answer from the host/);
    const old = new JoinSession({ ...token, expires: 10 }, relay, FAST, memoryStore());
    expect(old.expired).toBe(true);

    const host = new FakeHost(relay);
    const g = new JoinSession(P.parseToken(host.link)!, relay, FAST, memoryStore());
    await g.join("Robin");
    await waitFor(() => expect(g.snapshot.phase).toBe("live"));
    await host.send(P.channel(host.bcastSecret, "broadcast"), { k: "ended" }, host.guests.map((x) => x.tag));
    await waitFor(() => expect(g.snapshot.phase).toBe("ended"));
  });

  it("shows the welcome, joins with a name, and the live page", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const s = new JoinSession(P.parseToken(host.link)!, relay, FAST, memoryStore());
    render(<JoinPage session={s} appLink="platter://join/x" />);
    expect(screen.getByRole("heading", { name: "You're invited to listen along" })).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open in Platter" }).getAttribute("href")).toBe("platter://join/x");
    fireEvent.change(screen.getByLabelText("Your name"), { target: { value: "Robin" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Join" }));
    });
    await screen.findByRole("heading", { name: "Night Drive" });
    expect(screen.getByText("Listening with Sam")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Search Sam's music"), { target: { value: "tidal" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
    });
    const add = await screen.findByRole("button", { name: "Add Tidal Wave" });
    await act(async () => {
      fireEvent.click(add);
    });
    await screen.findByText("The Band · added by Robin");
    expect(screen.getByRole("button", { name: "Tidal Wave added" })).toBeTruthy();
  });

  it("explains a link that isn't an invite", () => {
    render(<JoinPage session={null} appLink={null} />);
    expect(screen.getByRole("heading", { name: "This link doesn't open a listening session" })).toBeTruthy();
  });
});

describe("a phone that slept", () => {
  it("joins again with the same name after a long quiet, since the host let the old guest go", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const real = Date.now.bind(Date);
    let ahead = 0;
    const spy = vi.spyOn(Date, "now").mockImplementation(() => real() + ahead);
    const s = new JoinSession(P.parseToken(host.link)!, relay, { ...FAST, awayMs: 8 * 60_000 }, memoryStore());
    await s.join("Robin");
    await waitFor(() => expect(s.snapshot.phase).toBe("live"));
    expect(host.guests).toHaveLength(1);
    const firstId = host.guests[0].id;
    // The host lets the quiet guest go, and the phone sleeps nine minutes
    // with no connection.
    host.guests = [];
    relay.down = true;
    ahead = 9 * 60_000;
    // Offline: it waits and keeps the session.
    await new Promise((r) => setTimeout(r, 300));
    expect(host.guests).toHaveLength(0);
    expect(s.snapshot.phase).not.toBe("ready");
    // The connection is back; the next ping gets through, and it joins again.
    relay.down = false;
    ahead += 61_000;
    await waitFor(() => expect(host.guests.map((g) => g.name)).toEqual(["Robin"]), { timeout: 3000 });
    expect(host.guests[0].id).not.toBe(firstId);
    await waitFor(() => expect(s.snapshot.phase).toBe("live"));
    await s.leave();
    spy.mockRestore();
  });

  it("a link that ran out while the phone slept keeps the session instead of leaving", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const real = Date.now.bind(Date);
    let ahead = 0;
    const spy = vi.spyOn(Date, "now").mockImplementation(() => real() + ahead);
    try {
      const s = new JoinSession(P.parseToken(host.link)!, relay, { ...FAST, awayMs: 8 * 60_000 }, memoryStore());
      await s.join("Robin");
      await waitFor(() => expect(s.snapshot.phase).toBe("live"));
      const firstId = host.guests[0].id;
      ahead = 2 * 3600_000;
      await host.state();
      await new Promise((r) => setTimeout(r, 300));
      // It can't join again on a link that ran out, so it doesn't say goodbye.
      expect(host.guests.map((g) => g.id)).toEqual([firstId]);
      expect(s.snapshot.phase).toBe("live");
      expect(s.keptName).toBe("Robin");
      await s.leave();
      // Joining fresh on it says so, and keeps the name for one tap.
      await s.join("Robin");
      expect(s.snapshot.phase).toBe("ready");
      expect(s.snapshot.error).toBe("This invite has run out. Ask for a new link.");
      expect(s.keptName).toBe("Robin");
    } finally {
      spy.mockRestore();
    }
  });

  it("a tab the phone reloaded after a long while joins again instead of talking to no one", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const store = memoryStore();
    const first = new JoinSession(P.parseToken(host.link)!, relay, { ...FAST, awayMs: 8 * 60_000 }, store);
    await first.join("Robin");
    await waitFor(() => expect(first.snapshot.phase).toBe("live"));
    // The tab is thrown away; nine minutes later the page loads again.
    const kept = [...store.m.entries()][0];
    const k = JSON.parse(kept[1]) as { at: number };
    store.m.set(kept[0], JSON.stringify({ ...k, at: k.at - 9 * 60_000 }));
    const again = new JoinSession(P.parseToken(host.link)!, relay, { ...FAST, awayMs: 8 * 60_000 }, store);
    const firstId = host.guests[0].id;
    expect(again.resume()).toBe(true);
    await host.state();
    await waitFor(() => expect(host.guests.map((g) => g.name)).toEqual(["Robin"]));
    await waitFor(() => expect(host.guests[0].id).not.toBe(firstId));
    await waitFor(() => expect(again.snapshot.phase).toBe("live"));
    await again.leave();
    await first.leave();
  });

  it("a rejoin with no answer keeps the session and tries again later", async () => {
    const relay = new FakeRelay();
    const host = new FakeHost(relay);
    const store = memoryStore();
    const real = Date.now.bind(Date);
    let ahead = 0;
    const spy = vi.spyOn(Date, "now").mockImplementation(() => real() + ahead);
    try {
      const s = new JoinSession(P.parseToken(host.link)!, relay, { ...FAST, answerMs: 200, awayMs: 8 * 60_000 }, store);
      await s.join("Robin");
      await waitFor(() => expect(s.snapshot.phase).toBe("live"));
      host.guests = [];
      host.answering = false;
      ahead = 9 * 60_000;
      await waitFor(() => expect(s.snapshot.phase).toBe("hostGone"), { timeout: 3000 });
      expect(store.m.size).toBe(1);
      // Kept as one to try again, so a reload still does.
      expect(JSON.parse([...store.m.values()][0]).stale).toBe(true);
      expect(s.keptName).toBe("Robin");
      host.answering = true;
      ahead += 61_000;
      await waitFor(() => expect(host.guests.map((g) => g.name)).toEqual(["Robin"]), { timeout: 3000 });
      await waitFor(() => expect(s.snapshot.phase).toBe("live"));
      await s.leave();
    } finally {
      spy.mockRestore();
    }
  });
});
