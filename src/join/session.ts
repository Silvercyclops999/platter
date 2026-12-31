/**
 * Being in a listening session from the join page: always in the room (the
 * music plays on the host's speaker). Joins with the link's invite, follows
 * the host's state, asks for what the person taps, and picks up again after a
 * reload from what this tab kept (sessionStorage, this tab only).
 */
import * as P from "./protocol";
import { type Relay, RelayError } from "./relay";

export type Phase = "ready" | "joining" | "live" | "hostGone" | "ended" | "removed";

export interface SongRow {
  key: string;
  title: string | null;
  artist: string | null;
  /** The name of whoever added it. */
  by: string | null;
}

export interface View {
  phase: Phase;
  /** Why joining didn't work, or a request was turned down. */
  error: string | null;
  hostName: string | null;
  people: { id: string; name: string; host: boolean; me: boolean; room: boolean }[];
  now: (SongRow & { unreleased: boolean; positionMs: number; durationMs: number; playing: boolean; at: number }) | null;
  queue: SongRow[];
  canControl: boolean;
  relayTrouble: string | null;
}

interface Kept {
  me: string;
  g: string;
  b: string;
  e: number;
  c: number;
  name: string;
  host: string;
  /** When the host last heard from this tab (unix ms), kept across reloads. */
  at?: number;
  /** A rejoin that got no answer, to try again even after a reload. */
  stale?: boolean;
}

export interface Timing {
  answerMs: number;
  /** The host sends at least this often while people listen, plus a grace. */
  hostGoneMs: number;
  pingMs: number;
  /**
   * Quiet this long (a locked phone runs no timers) and the host has likely
   * let this guest go, so join again with the same name. Under the host's
   * ten minutes.
   */
  awayMs?: number;
  retryMs: number;
}

const TIMING: Timing = { answerMs: 20_000, hostGoneMs: 210_000, pingMs: 180_000, retryMs: 2_000, awayMs: 8 * 60_000 };

export interface Store {
  get(k: string): string | null;
  set(k: string, v: string): void;
  remove(k: string): void;
}

function sessionStore(): Store {
  try {
    const s = window.sessionStorage;
    return { get: (k) => s.getItem(k), set: (k, v) => s.setItem(k, v), remove: (k) => s.removeItem(k) };
  } catch {
    const m = new Map<string, string>();
    return { get: (k) => m.get(k) ?? null, set: (k, v) => void m.set(k, v), remove: (k) => void m.delete(k) };
  }
}

export class JoinSession {
  private view: View = { phase: "ready", error: null, hostName: null, people: [], now: null, queue: [], canControl: false, relayTrouble: null };
  private subs = new Set<(v: View) => void>();
  private kept: Kept | null = null;
  private chans: { up: P.Channel; down: P.Channel; tag: Uint8Array; bcast: P.Channel } | null = null;
  private listening: { close(): void } | null = null;
  private since: string | null = null;
  private last = new Map<string, number>();
  private heard = 0;
  private finds = new Map<string, ((r: P.Hit[]) => void)[]>();
  private hits = new Map<string, P.Song>();
  private timer: ReturnType<typeof setInterval> | null = null;
  private pinged = 0;
  private sent = 0;
  /** A reloaded tab the host hadn't heard from in a long while. */
  private stale = false;
  private rejoining = false;
  private rejoinAt = 0;
  /** The name last joined with, kept for a one-tap join after a rejoin fails. */
  private lastName: string | null = null;
  private state: P.SessionState | null = null;
  private arrived = 0;
  private readonly key: string;

  constructor(
    private readonly token: P.Token,
    private readonly relay: Relay,
    private readonly t: Timing = TIMING,
    private readonly store: Store = sessionStore(),
    private readonly now: () => number = () => Date.now(),
  ) {
    this.key = `platter-join:${P.hex(token.session)}`;
    const raw = store.get(this.key);
    if (raw) {
      try {
        this.kept = JSON.parse(raw) as Kept;
      } catch {
        store.remove(this.key);
      }
    }
  }

  get snapshot(): View {
    return this.view;
  }

  /** The name typed last time in this tab, if it joined before. */
  get keptName(): string | null {
    return this.kept?.name ?? this.lastName;
  }

  get expired(): boolean {
    return this.token.expires * 1000 <= this.now();
  }

  subscribe(f: (v: View) => void): () => void {
    this.subs.add(f);
    f(this.view);
    return () => this.subs.delete(f);
  }

  private set(patch: Partial<View>) {
    this.view = { ...this.view, ...patch };
    for (const f of this.subs) f(this.view);
  }

  /** Pick up a session this tab was already in (after a reload). */
  resume(): boolean {
    if (!this.kept) return false;
    // A tab the phone threw away and reloaded: when the host last heard it.
    this.sent = this.kept.at ?? 0;
    const away = this.t.awayMs;
    // Decided now, since the hello on reconnect counts as contact.
    this.stale = !!this.kept.stale || (!!away && !!this.sent && this.now() - this.sent > away);
    this.enter(this.kept);
    return true;
  }

  async join(name: string): Promise<void> {
    const clean = name.replace(/\p{Cc}/gu, "").trim().slice(0, 40) || "Guest";
    this.lastName = clean;
    if (this.expired) return this.set({ phase: "ready", error: "This invite has run out. Ask for a new link." });
    this.set({ phase: "joining", error: null });
    const { up, down } = P.inviteChannels(this.token);
    const n = P.hex(P.random(8));
    const keys = P.webKeys();
    let answered: (k: Kept | string) => void = () => {};
    const answer = new Promise<Kept | string>((r) => (answered = r));
    const seed = P.tokenSeed(this.token);
    const sub = this.relay.subscribe([down.topic], null, (e) => {
      if (e.kind === "open") {
        const hi: P.Envelope = { r: "g", f: n, c: 1, x: this.now() + P.TTL_MS, m: { k: "hi", n, x: P.b64(keys.publicKey), name: clean } };
        this.relay.publish(up.topic, P.seal(up, hi)).catch((err: unknown) => answered(err instanceof RelayError ? err.message : "Couldn't reach the relay."));
      } else if (e.kind === "message" && e.topic === down.topic) {
        const env = P.open(down, e.body, this.now());
        if (!env || env.r !== "h") return;
        const m = env.m as P.Msg & { n?: string };
        if (m.n !== n) return;
        if (m.k === "refused") {
          const why = (m as { why: string }).why;
          answered(why === "full" ? "This listening session is full." : why === "expired" ? "This invite has run out. Ask for a new link." : "This link was replaced. Ask for the new one.");
        } else if (m.k === "greeted") {
          const g = m as { x: string; sealed: string };
          const hostKey = P.unb64(g.x);
          const key = hostKey && keys.finish(seed, hostKey);
          const plain = key && P.openWith(key, P.welcomeAad(n), g.sealed);
          if (!plain) return answered("The host's answer didn't open. Ask for a new link.");
          const w = JSON.parse(new TextDecoder().decode(plain)) as P.Welcome;
          answered({ me: w.id, g: w.g, b: w.b, e: w.e, c: 0, name: clean, host: w.host.name.slice(0, 40) });
        }
      } else if (e.kind === "closed") {
        answered("Couldn't reach the relay. Check your connection.");
      }
    });
    const timeout = setTimeout(() => answered("No answer from the host. They may have ended the session, or the link was replaced."), this.t.answerMs);
    const got = await answer;
    clearTimeout(timeout);
    sub.close();
    if (typeof got === "string") return this.set({ phase: "ready", error: got });
    this.kept = got;
    this.save();
    this.enter(got);
  }

  private save() {
    if (this.kept) this.store.set(this.key, JSON.stringify(this.kept));
  }

  private enter(k: Kept) {
    const g = P.unb64(k.g);
    const b = P.unb64(k.b);
    if (!g || !b) {
      this.store.remove(this.key);
      this.kept = null;
      return this.set({ phase: "ready", error: null });
    }
    const gc = P.guestChannels(g);
    this.chans = { ...gc, bcast: P.channel(b, "broadcast") };
    this.heard = this.now();
    this.set({ phase: "live", hostName: k.host, error: null });
    this.listen();
    this.timer ??= setInterval(() => this.tick(), 1000);
  }

  private listen() {
    this.listening?.close();
    const c = this.chans;
    if (!c) return;
    this.listening = this.relay.subscribe([c.bcast.topic, c.down.topic], this.since, (e) => {
      if (e.kind === "open") {
        this.set({ relayTrouble: null });
        void this.send({ k: "hello", name: this.kept?.name ?? "Guest", rm: true });
      } else if (e.kind === "message") {
        this.since = e.id;
        this.onHost(e.topic, e.body);
      } else if (this.listening && (this.view.phase === "live" || this.view.phase === "hostGone")) {
        this.set({ relayTrouble: "Can't reach the relay. Trying again…" });
        setTimeout(() => this.listen(), this.t.retryMs);
      }
    });
  }

  private tick() {
    const live = this.view.phase === "live";
    if (live && this.now() - this.heard > this.t.hostGoneMs) this.set({ phase: "hostGone" });
    if ((live || this.view.phase === "hostGone") && this.now() - this.pinged > this.t.pingMs) {
      this.pinged = this.now();
      void this.send({ k: "ping" });
    }
  }

  private onHost(topic: string, body: string) {
    const c = this.chans;
    if (!c || !this.kept) return;
    const bcast = topic === c.bcast.topic;
    if (!bcast && topic !== c.down.topic) return;
    const env = P.open(bcast ? c.bcast : c.down, body, this.now(), bcast ? c.tag : undefined);
    if (!env || env.r !== "h" || env.f !== "host") return;
    const lane = bcast ? `b${this.kept.e}` : "d";
    if (env.c <= (this.last.get(lane) ?? 0)) return;
    this.last.set(lane, env.c);
    this.heard = this.now();
    const m = env.m;
    if (m.k === "state") {
      this.state = m as P.SessionState;
      this.arrived = this.now();
      this.showState();
    } else if (m.k === "ended" || m.k === "removed") {
      this.stop(m.k === "ended" ? "ended" : "removed");
    } else if (m.k === "rekey") {
      const r = m as { b: string; e: number };
      if (r.e > this.kept.e && P.unb64(r.b)) {
        this.kept = { ...this.kept, b: r.b, e: r.e };
        this.save();
        this.chans = { ...c, bcast: P.channel(P.unb64(r.b)!, "broadcast") };
        this.listen();
      }
    } else if (m.k === "denied") {
      this.set({ error: (m as { msg: string }).msg });
    } else if (m.k === "found") {
      const f = m as { q: string; r: P.Hit[] };
      for (const h of f.r) this.hits.set(h.k, h.s);
      const waiting = this.finds.get(f.q) ?? [];
      this.finds.delete(f.q);
      for (const w of waiting) w(f.r);
    }
  }

  private showState() {
    const st = this.state;
    if (!st || !this.kept) return;
    const me = this.kept.me;
    const name = (id?: string) => (id ? (st.ppl.find((p) => p.id === id)?.name ?? null) : null);
    this.set({
      phase: this.view.phase === "hostGone" ? "live" : this.view.phase,
      hostName: st.ppl.find((p) => p.id === "host")?.name ?? this.kept.host,
      people: st.ppl.map((p) => ({ id: p.id, name: p.name, host: p.id === "host", me: p.id === me, room: p.id === "host" || !!p.rm })),
      canControl: st.ctl,
      now: st.t
        ? {
            key: st.t,
            title: st.ts?.n ?? null,
            artist: st.ts?.a ?? null,
            unreleased: !!st.ts?.u,
            by: name(st.tby),
            positionMs: P.hostSpot(st, this.arrived, this.arrived),
            durationMs: st.d,
            playing: st.pl,
            at: this.arrived,
          }
        : null,
      queue: st.q.map((q) => ({ key: q.k, title: q.s?.n ?? null, artist: q.s?.a ?? null, by: name(q.by) })),
    });
  }

  private async send(m: P.Msg): Promise<void> {
    const c = this.chans;
    if (!c || !this.kept) return;
    this.kept = { ...this.kept, c: this.kept.c + 1 };
    this.save();
    const env: P.Envelope = { r: "g", f: this.kept.me, c: this.kept.c, x: this.now() + P.TTL_MS, m };
    try {
      await this.relay.publish(c.up.topic, P.seal(c.up, env));
      // Only what reached the relay counts as the host hearing from us.
      const now = this.now();
      const away = this.t.awayMs;
      const gap = this.sent ? now - this.sent : 0;
      this.sent = now;
      if (this.kept) {
        this.kept = { ...this.kept, at: now };
        this.save();
      }
      // Back in touch after a long gap: the host has likely let this guest
      // go and moved its updates to a new key, so join again. A link that
      // ran out can't, so it stays as it is.
      const due = !!away && (this.stale || gap > away) && m.k !== "leave" && !this.rejoining && !this.expired && now - this.rejoinAt > this.t.answerMs * 3;
      if (due && (this.view.phase === "live" || this.view.phase === "hostGone")) void this.rejoin();
    } catch (e) {
      this.set({ error: e instanceof Error ? e.message : "Couldn't reach the relay." });
      throw e;
    }
  }

  /** Play, pause, skip for everyone (when the host allows it). */
  async control(op: "play" | "pause" | "next" | "previous"): Promise<void> {
    if (!this.view.canControl) return this.set({ error: `${this.view.hostName ?? "The host"} only lets others add songs.` });
    this.set({ error: null });
    await this.send({ k: "cmd", op }).catch(() => {});
  }

  /** Search the host's music. Empty for under two letters. */
  async find(q: string): Promise<P.Hit[]> {
    const text = q.replace(/\p{Cc}/gu, "").trim().slice(0, 100);
    if ([...text].length < 2) return [];
    const got = new Promise<P.Hit[]>((resolve, reject) => {
      const list = this.finds.get(text) ?? [];
      list.push(resolve);
      this.finds.set(text, list);
      setTimeout(() => reject(new Error("No answer from the host. Try again in a moment.")), this.t.answerMs);
    });
    try {
      await this.send({ k: "cmd", op: "find", q: text });
    } catch (e) {
      got.catch(() => {});
      throw e;
    }
    return got;
  }

  /** Add a song a search found to the session's queue. */
  async add(hit: P.Hit): Promise<void> {
    this.set({ error: null });
    await this.send({ k: "cmd", op: "add", ids: [hit.k], songs: [this.hits.get(hit.k) ?? hit.s] });
  }

  /** Join again as someone new after a long sleep; the host forgot the old one. */
  private async rejoin(): Promise<void> {
    const old = this.kept;
    if (!old) return;
    this.rejoining = true;
    this.rejoinAt = this.now();
    // In case the host still has the old one, so it doesn't count twice.
    await this.send({ k: "leave" }).catch(() => {});
    this.listening?.close();
    this.listening = null;
    this.kept = null;
    this.chans = null;
    this.since = null;
    this.stale = false;
    try {
      await this.join(old.name);
    } finally {
      this.rejoining = false;
    }
    if (this.kept) {
      this.sent = this.now();
      return;
    }
    // No answer or no connection: keep the old session and try again on the
    // next message that gets through. A clear no (full, replaced, run out)
    // shows on the Join screen, with the name filled in.
    const err = this.view.error ?? "";
    const no = /^(This listening session is full|This invite has run out|This link was replaced|The host.s answer didn.t open)/.test(err);
    if (!no) {
      this.kept = { ...old, stale: true };
      this.save();
      this.stale = true;
      this.enter(this.kept);
      this.set({ phase: "hostGone" });
    } else {
      this.store.remove(this.key);
      if (this.timer) clearInterval(this.timer);
      this.timer = null;
    }
  }

  async leave(): Promise<void> {
    if (this.view.phase === "live" || this.view.phase === "hostGone") await this.send({ k: "leave" }).catch(() => {});
    this.stop("ended", true);
  }

  private stop(phase: Phase, left = false) {
    this.listening?.close();
    this.listening = null;
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    this.store.remove(this.key);
    this.kept = null;
    this.chans = null;
    this.set(left ? { phase: "ready", now: null, queue: [], people: [], error: null } : { phase });
  }
}
