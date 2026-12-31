/**
 * The relay (an ntfy server) from a browser: publish with a POST, listen with
 * a long GET of `<topics>/json`, one JSON object a line. Errors never say the
 * address: it has the topic names in it.
 */

export type RelayEvent = { kind: "open" } | { kind: "message"; id: string; topic: string; body: string } | { kind: "closed" };

export interface Relay {
  publish(topic: string, body: string): Promise<void>;
  /** Listen until `close()`; `since` picks up after the last message seen. */
  subscribe(topics: string[], since: string | null, on: (e: RelayEvent) => void): { close(): void };
}

export class RelayError extends Error {
  constructor(public readonly busy: boolean) {
    super(busy ? "The relay is busy. Try again in a little while." : "Couldn't reach the relay. Check your connection.");
  }
}

const ok = (t: string) => /^[0-9a-f]{40}$/.test(t);

/** ntfy sends a keepalive about every 45 s; a stream quiet for longer than this died without saying so. */
export const IDLE_MS = 120_000;

export function ntfy(base: string, f: typeof fetch = (...a) => fetch(...a), idleMs = IDLE_MS): Relay {
  const root = base.replace(/\/+$/, "");
  return {
    async publish(topic, body) {
      if (!ok(topic)) throw new RelayError(false);
      let res: Response;
      try {
        res = await f(`${root}/${topic}`, { method: "POST", body, headers: { "X-Firebase": "no", "Content-Type": "text/plain" } });
      } catch {
        throw new RelayError(false);
      }
      if (!res.ok) throw new RelayError(res.status === 429);
    },
    subscribe(topics, since, on) {
      const ctl = new AbortController();
      let closed = false;
      let idle: ReturnType<typeof setTimeout> | null = null;
      // A phone that slept can leave a stream open that never brings anything again.
      const alive = () => {
        if (idle) clearTimeout(idle);
        idle = setTimeout(() => ctl.abort(), idleMs);
      };
      alive();
      void (async () => {
        try {
          if (!topics.every(ok)) throw new RelayError(false);
          const url = `${root}/${topics.join(",")}/json${since && /^[A-Za-z0-9]{1,64}$/.test(since) ? `?since=${since}` : ""}`;
          const res = await f(url, { signal: ctl.signal });
          if (!res.ok || !res.body) throw new RelayError(res.status === 429);
          const reader = res.body.getReader();
          const dec = new TextDecoder();
          let buf = "";
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            alive();
            buf += dec.decode(value, { stream: true });
            let nl: number;
            while ((nl = buf.indexOf("\n")) >= 0) {
              const line = buf.slice(0, nl).trim();
              buf = buf.slice(nl + 1);
              if (!line) continue;
              try {
                const v = JSON.parse(line) as { event?: string; id?: string; topic?: string; message?: string };
                if (v.event === "open") on({ kind: "open" });
                else if (v.event === "message" && v.id && v.topic && typeof v.message === "string") on({ kind: "message", id: v.id, topic: v.topic, body: v.message });
              } catch {
                // Not a line we know.
              }
            }
            if (buf.length > 256 * 1024) break;
          }
        } catch {
          // Closed by us, or the connection dropped: said below.
        }
        if (idle) clearTimeout(idle);
        if (!closed) on({ kind: "closed" });
      })();
      return {
        close() {
          closed = true;
          ctl.abort();
        },
      };
    },
  };
}
