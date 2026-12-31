/**
 * A relay in memory and the host's side of a listening session, for the
 * join page's tests (and for looking at the page without a real host).
 */
import { x25519 } from "@noble/curves/ed25519.js";
import * as P from "../join/protocol";
import type { Relay, RelayEvent } from "../join/relay";

/** A relay in memory: every listener of a topic gets every message. */
export class FakeRelay implements Relay {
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
export class FakeHost {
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
  /** Off: join requests get no answer, like a host that went away. */
  answering = true;
  constructor(private relay: FakeRelay) {
    const { up, down } = P.inviteChannels(this.token);
    relay.subscribe([up.topic], null, (e) => {
      if (e.kind !== "message") return;
      const env = P.open(up, e.body, Date.now());
      if (!env || env.m.k !== "hi" || !this.answering) return;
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
    const g = this.guests.find((x) => x.id === id);
    if (!g) return;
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

