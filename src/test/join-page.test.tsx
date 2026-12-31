import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { x25519 } from "@noble/curves/ed25519.js";
import { describe, expect, it } from "vitest";
import { JoinPage } from "../join/JoinPage";
import * as P from "../join/protocol";
import type { Relay, RelayEvent } from "../join/relay";
import { JoinSession, type Store, type Timing } from "../join/session";

/** A relay in memory: every listener of a topic gets every message. */
class FakeRelay implements Relay {
  private subs: { topics: string[]; on: (e: RelayEvent) => void; live: boolean }[] = [];
  private n = 0;
  down = false;
  published: { topic: string; body: string }[] = [];
  async publish(topic: string, body: string) {
    if (this.down) throw new Error("down");
    this.published.push({ topic, body });
    const id = `m${++this.n}`;
    for (const s of [...this.subs]) if (s.live && s.topics.includes(topic)) queueMicrotask(() => s.live && s.on({ kind: "message", id, topic, body }));
  }
  subscribe(topics: string[], _since: string | null, on: (e: RelayEvent) => void) {
    const s = { topics, on, live: true };
    this.subs.push(s);
    queueMicrotask(() => s.live && on({ kind: "open" }));
    return { close: () => void (s.live = false) };
  }
}

/** The host's side, as Platter does it (social::listen), for the page to talk to. */
class FakeHost {
  token: P.Token = { session: P.random(16), secret: P.random(16), expires: Math.floor(Date.now() / 1000) + 3600, relay: null };
  bcastSecret = P.random(32);
  guests: { id: string; name: string; up: P.Channel; down: P.Channel; tag: Uint8Array; rm: boolean }[] = [];
  queue: { k: string; by?: string; s: P.Song }[] = [];
  ctl = true;
  playing = true;
  library: P.Hit[] = [
    { k: "t1", s: { n: "Tidal Wave", a: "The Band", d: 200_000 } },
    { k: "t2", s: { n: "Tidal Pool", a: "Another Band", d: 180_000 } },
  ];
  c = 0;
  constructor(private relay: FakeRelay) {
    const { up, down } = P.inviteChannels(this.token);
    relay.subscribe([up.topic], null, (e) => {
      if (e.kind !== "message") return;
      const env = P.open(up, e.body, Date.now());
      if (!env || env.m.k !== "hi") return;
      const hi = env.m as { n: string; x: string; name: string };
      const hs = x25519.utils.randomSecretKey();
      const shared = x25519.getSharedSecret(hs, P.unb64(hi.x)!);
      const key = P.derive(new Uint8Array([...P.tokenSeed(this.token), ...shared]), "web join");
      const g = P.random(32);
      const id = P.hex(P.random(8));
      const welcome: P.Welcome = { id, g: P.b64(g), b: P.b64(this.bcastSecret), e: 0, host: { id: "host", name: "Sam" }, srv: "abc" };
      const gc = P.guestChannels(g);
      this.guests.push({ id, name: hi.name, ...gc, rm: true });
      relay.subscribe([gc.up.topic], null, (ev) => ev.kind === "message" && this.onGuest(id, ev.body));
      void this.send(down, { k: "greeted", n: hi.n, x: P.b64(x25519.getPublicKey(hs)), sealed: P.sealWith(key, P.welcomeAad(hi.n), new TextEncoder().encode(JSON.stringify(welcome))) });
    });
  }
  get link() {
    return `https://silvercyclops999.github.io/platter/join/#${P.tokenText(this.token)}`;
  }
  async send(ch: P.Channel, m: P.Msg, tags: Uint8Array[] = []) {
    let text = P.seal(ch, { r: "h", f: "host", c: ++this.c, x: Date.now() + P.TTL_MS, m });
    if (tags.length) {
      const { hmac } = await import("@noble/hashes/hmac.js");
      const { sha256 } = await import("@noble/hashes/sha2.js");
      const all = new Uint8Array(tags.length * 16);
      tags.forEach((t, i) => all.set(hmac(sha256, t, new TextEncoder().encode(text)).slice(0, 16), i * 16));
      text += `.${P.b64(all)}`;
    }
    await this.relay.publish(ch.topic, text);
  }
  async state() {
    const st: P.SessionState = {
      srv: "abc",
      t: "a",
      ts: { n: "Night Drive", a: "The Band", d: 200_000 },
      p: 30_000,
      d: 200_000,
      pl: this.playing,
      q: this.queue,
      ctl: this.ctl,
      ppl: [{ id: "host", name: "Sam" }, ...this.guests.map((g) => ({ id: g.id, name: g.name, rm: g.rm }))],
      at: Date.now(),
    };
    await this.send(P.channel(this.bcastSecret, "broadcast"), { k: "state", ...st }, this.guests.map((g) => g.tag));
  }
  onGuest(id: string, body: string) {
    const g = this.guests.find((x) => x.id === id)!;
    const env = P.open(g.up, body, Date.now());
    if (!env || env.f !== id) return;
    const m = env.m as P.Msg & Partial<P.Op>;
    if (m.k === "hello") void this.state();
    if (m.k === "leave") this.guests = this.guests.filter((x) => x.id !== id);
    if (m.k !== "cmd") return;
    if (m.op === "find") void this.send(g.down, { k: "found", q: m.q!, r: this.library.filter((h) => h.s.n!.toLowerCase().includes(m.q!.toLowerCase())) });
    if (m.op === "add") {
      const known = this.library.find((h) => h.k === m.ids![0]);
      if (!known || known.s.n !== m.songs?.[0]?.n) void this.send(g.down, { k: "denied", msg: "Sam doesn't have that one." });
      else {
        this.queue.push({ k: known.k, by: id, s: known.s });
        void this.state();
      }
    }
    if (m.op === "pause") {
      if (!this.ctl) void this.send(g.down, { k: "denied", msg: "Sam only lets others add songs." });
      else {
        this.playing = false;
        void this.state();
      }
    }
  }
}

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
