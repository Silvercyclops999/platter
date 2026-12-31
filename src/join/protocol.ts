/**
 * The join page's side of a listening session, the same as Platter's own
 * (src-tauri/src/social/listen: seal.rs, invite.rs, wire.rs). Everything goes
 * through the relay sealed; this page never talks to anyone else.
 *
 * Channels: a topic and a key, both HMAC-SHA256 of a secret with a label.
 * Sealed text: "1." + base64url(nonce ‖ ChaCha20-Poly1305(json)), the topic
 * bound in as associated data; a broadcast adds "." + base64url(tags), one
 * 16-byte HMAC per guest. Joining: X25519 with the host, the key bound to the
 * invite secret (a web page has no SPAKE2).
 */
import { chacha20poly1305 } from "@noble/ciphers/chacha.js";
import { x25519 } from "@noble/curves/ed25519.js";
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";

const LABEL = "platter-listen-v1";
const enc = new TextEncoder();
const dec = new TextDecoder();

/** ntfy takes bodies up to 4096 bytes. */
export const MAX_BODY = 4000;
/** How long a sealed message counts. */
export const TTL_MS = 5 * 60_000;
const MAX_AHEAD_MS = 15 * 60_000;
const TAG_LEN = 16;

export function b64(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function unb64(text: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(text) || text.length % 4 === 1) return null;
  const s = atob(text.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((text.length + 3) % 4));
  return Uint8Array.from(s, (c) => c.charCodeAt(0));
}

export function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export function random(n: number): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(n));
}

/** A labelled key from a secret. */
export function derive(secret: Uint8Array, label: string): Uint8Array {
  return hmac(sha256, secret, enc.encode(`${LABEL} ${label}`));
}

export interface Channel {
  topic: string;
  key: Uint8Array;
}

export function channel(secret: Uint8Array, name: string): Channel {
  return { topic: hex(derive(secret, `${name} topic`).slice(0, 20)), key: derive(secret, `${name} key`) };
}

function aad(ch: Channel): Uint8Array {
  return enc.encode(`${LABEL}\n${ch.topic}`);
}

/** What's inside a sealed message. */
export interface Envelope {
  /** "h" host, "g" guest. */
  r: "h" | "g";
  f: string;
  c: number;
  x: number;
  m: Msg;
}

export function seal(ch: Channel, env: Envelope, nonce: Uint8Array = random(12)): string {
  const ct = chacha20poly1305(ch.key, nonce, aad(ch)).encrypt(enc.encode(JSON.stringify(env)));
  return `1.${b64(concat(nonce, ct))}`;
}

/** Open what [`seal`] made; `tagKey` for a broadcast. Null when it doesn't open, is a forgery or ran out. */
export function open(ch: Channel, text: string, nowMs: number, tagKey?: Uint8Array): Envelope | null {
  if (text.length > 64 * 1024) return null;
  const parts = text.trim().split(".");
  if (parts[0] !== "1" || parts.length < 2 || parts.length > 3) return null;
  if (tagKey) {
    const tags = parts[2] === undefined ? null : unb64(parts[2]);
    if (!tags) return null;
    const want = hmac(sha256, tagKey, enc.encode(`1.${parts[1]}`)).slice(0, TAG_LEN);
    let found = false;
    for (let i = 0; i + TAG_LEN <= tags.length; i += TAG_LEN) {
      let diff = 0;
      for (let j = 0; j < TAG_LEN; j++) diff |= tags[i + j] ^ want[j];
      found = found || diff === 0;
    }
    if (!found) return null;
  }
  const raw = unb64(parts[1]);
  if (!raw || raw.length < 12 + 16) return null;
  try {
    const plain = chacha20poly1305(ch.key, raw.slice(0, 12), aad(ch)).decrypt(raw.slice(12));
    const env = JSON.parse(dec.decode(plain)) as Envelope;
    if (typeof env.x !== "number" || env.x < nowMs || env.x > nowMs + MAX_AHEAD_MS) return null;
    return env;
  } catch {
    return null;
  }
}

/** Seal with a plain key (the join answer). */
export function sealWith(key: Uint8Array, ad: string, plain: Uint8Array, nonce: Uint8Array = random(12)): string {
  return b64(concat(nonce, chacha20poly1305(key, nonce, enc.encode(ad)).encrypt(plain)));
}

export function openWith(key: Uint8Array, ad: string, text: string): Uint8Array | null {
  const raw = unb64(text);
  if (!raw || raw.length < 12 + 16) return null;
  try {
    return chacha20poly1305(key, raw.slice(0, 12), enc.encode(ad)).decrypt(raw.slice(12));
  } catch {
    return null;
  }
}

export const welcomeAad = (n: string) => `${LABEL} welcome\n${n}`;

// ---- the invite ----------------------------------------------------------------

export interface Token {
  session: Uint8Array;
  secret: Uint8Array;
  /** Unix seconds. */
  expires: number;
  /** The relay, when the host uses its own. */
  relay: string | null;
}

/** The invite in a join link (the part after the #, or a platter://join/ link). */
export function parseToken(raw: string): Token | null {
  let t = raw.trim();
  const hash = t.indexOf("#");
  if (hash >= 0) t = t.slice(hash + 1);
  else if (t.toLowerCase().startsWith("platter://join/")) t = t.slice("platter://join/".length);
  if (t.length > 400) return null;
  const b = unb64(t);
  if (!b || b.length < 37 || b[0] !== 1) return null;
  const expires = new DataView(b.buffer, b.byteOffset + 33, 4).getUint32(0, false);
  let relay: string | null = null;
  if (b.length > 37) {
    relay = dec.decode(b.slice(37));
    // Only a secure public address, like Platter itself allows.
    if (!/^https:\/\/[^/?#@\s]+(\/[^?#\s]*)?$/.test(relay)) return null;
  }
  return { session: b.slice(1, 17), secret: b.slice(17, 33), expires, relay };
}

export const tokenSeed = (t: Token) => concat(t.session, t.secret);

export function tokenText(t: Token): string {
  const expires = new Uint8Array(4);
  new DataView(expires.buffer).setUint32(0, t.expires, false);
  return b64(concat(new Uint8Array([1]), t.session, t.secret, expires, t.relay ? enc.encode(t.relay) : new Uint8Array()));
}

export const inviteChannels = (t: Token) => ({ up: channel(tokenSeed(t), "invite up"), down: channel(tokenSeed(t), "invite down") });

export function guestChannels(secret: Uint8Array) {
  return { up: channel(secret, "guest up"), down: channel(secret, "guest down"), tag: derive(secret, "guest tag") };
}

/** The X25519 half this page sends, and the key both sides take once the host answers. */
export function webKeys(secretKey: Uint8Array = x25519.utils.randomSecretKey()) {
  return {
    publicKey: x25519.getPublicKey(secretKey),
    finish(seed: Uint8Array, hostPublic: Uint8Array): Uint8Array | null {
      try {
        const shared = x25519.getSharedSecret(secretKey, hostPublic);
        if (shared.every((b) => b === 0)) return null;
        return derive(concat(seed, shared), "web join");
      } catch {
        return null;
      }
    },
  };
}

// ---- the messages (wire.rs) ------------------------------------------------------

export interface Song {
  mb?: string;
  n?: string;
  a?: string;
  d?: number;
  u?: boolean;
}

export interface Person {
  id: string;
  name: string;
  av?: string;
  rm?: boolean;
}

export interface Queued {
  k: string;
  by?: string;
  s?: Song;
}

export interface SessionState {
  srv: string;
  t: string | null;
  ts?: Song;
  tby?: string;
  p: number;
  d: number;
  pl: boolean;
  q: Queued[];
  ctl: boolean;
  ppl: Person[];
  at?: number;
}

export interface Hit {
  k: string;
  s: Song;
}

export type Op =
  | { op: "play" }
  | { op: "pause" }
  | { op: "next" }
  | { op: "previous" }
  | { op: "seek"; ms: number }
  | { op: "add"; ids: string[]; songs?: Song[] }
  | { op: "move"; from: number; to: number }
  | { op: "find"; q: string };

export interface Welcome {
  id: string;
  g: string;
  b: string;
  e: number;
  host: Person;
  srv: string;
}

export type Msg =
  | { k: "hi"; n: string; x: string; name: string }
  | { k: "greeted"; n: string; x: string; sealed: string }
  | { k: "refused"; n: string; why: "used" | "expired" | "full" }
  | ({ k: "state" } & SessionState)
  | { k: "ended" }
  | { k: "rekey"; b: string; e: number }
  | { k: "removed" }
  | { k: "denied"; msg: string }
  | { k: "hello"; name: string; rm?: boolean }
  | { k: "ping" }
  | ({ k: "cmd" } & Op)
  | { k: "leave" }
  | { k: "found"; q: string; r: Hit[] }
  | { k: string };

/**
 * Where the host is now. The clock stamp counts when it was within 10 s of
 * this clock as the state arrived (the clocks agree); otherwise the state is
 * taken as a quarter second old when it arrived.
 */
export function hostSpot(st: Pick<SessionState, "p" | "d" | "pl" | "at">, nowMs: number, arrivedMs: number): number {
  const base = st.at && Math.abs(arrivedMs - st.at) <= 10_000 && st.at <= arrivedMs ? st.at : arrivedMs - 250;
  const at = st.pl ? st.p + Math.max(0, nowMs - base) : st.p;
  return st.d > 0 ? Math.min(at, st.d) : at;
}
