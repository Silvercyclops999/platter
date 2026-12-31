import { Check, Pause, Play, Plus, SkipBack, SkipForward } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { Hit } from "./protocol";
import type { JoinSession, SongRow, View } from "./session";

function useView(s: JoinSession): View {
  return useSyncExternalStore(
    (f) => s.subscribe(() => f()),
    () => s.snapshot,
  );
}

function clock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** Someone's face: their name's first letter. */
function Face({ name, size = 28 }: { name: string; size?: number }) {
  const letter = [...(name.trim() || "?")][0].toUpperCase();
  return (
    <span className="face" style={{ width: size, height: size, fontSize: Math.round(size * 0.46) }} aria-hidden="true">
      {letter}
    </span>
  );
}

function songLine(s: Pick<SongRow, "title" | "artist">, unreleased = false): { title: string; artist: string } {
  if (!s.title) return { title: unreleased ? "An unreleased song" : "A song", artist: s.artist ?? "" };
  return { title: s.title, artist: s.artist ?? "" };
}

/** The page someone opens from an invite link: join without Platter, in the room. */
export function JoinPage({ session, appLink }: { session: JoinSession | null; appLink: string | null }) {
  if (!session || !appLink) {
    return (
      <main className="join">
        <section className="card">
          <h1 className="title">This link doesn't open a listening session</h1>
          <p className="lede">Ask whoever sent it for the invite link again. It should end in a long code after a #.</p>
        </section>
      </main>
    );
  }
  return <Joined session={session} appLink={appLink} />;
}

function Joined({ session, appLink }: { session: JoinSession; appLink: string }) {
  const v = useView(session);
  useEffect(() => {
    session.resume();
  }, [session]);
  if (v.phase === "ready" || v.phase === "joining") return <Welcome session={session} v={v} appLink={appLink} />;
  if (v.phase === "ended" || v.phase === "removed") {
    return (
      <main className="join">
        <section className="card">
          <h1 className="title">{v.phase === "ended" ? `${v.hostName ?? "The host"} ended the session` : `${v.hostName ?? "The host"} took you out of the session`}</h1>
          <p className="lede">Thanks for listening. You can close this page.</p>
        </section>
      </main>
    );
  }
  return <Live session={session} v={v} />;
}

function Welcome({ session, v, appLink }: { session: JoinSession; v: View; appLink: string }) {
  const [name, setName] = useState(session.keptName ?? "");
  const joining = v.phase === "joining";
  if (session.expired) {
    return (
      <main className="join">
        <section className="card">
          <h1 className="title">This invite has run out</h1>
          <p className="lede">Ask for a new link.</p>
        </section>
      </main>
    );
  }
  return (
    <main className="join">
      <section className="card welcome">
        <div className="record record--still" aria-hidden="true">
          <span className="record__label" />
        </div>
        <h1 className="title">You're invited to listen along</h1>
        <p className="lede">The music plays on the host's speaker. You'll see what's on, add songs, and skip if they let you. No account, nothing to install.</p>
        <form
          className="join-form"
          onSubmit={(e) => {
            e.preventDefault();
            void session.join(name);
          }}
        >
          <label className="field">
            <span className="field__label">Your name</span>
            <input className="input" value={name} maxLength={40} autoComplete="nickname" autoFocus onChange={(e) => setName(e.target.value)} placeholder="So people know who added what" />
          </label>
          <button className="btn btn--primary" type="submit" disabled={joining}>
            {joining ? "Joining…" : "Join"}
          </button>
        </form>
        {v.error && (
          <p className="note note--error" role="alert">
            {v.error}
          </p>
        )}
        <p className="app-line">
          Have Platter? <a href={appLink}>Open in Platter</a> to listen from anywhere.
        </p>
      </section>
    </main>
  );
}

/** Where the host's song is, ticking along between states. */
function useSpot(now: View["now"]): number {
  const [t, setT] = useState(() => Date.now());
  useEffect(() => {
    if (!now?.playing) return;
    const id = setInterval(() => setT(Date.now()), 500);
    return () => clearInterval(id);
  }, [now?.playing, now?.at]);
  if (!now) return 0;
  return now.playing ? Math.min(now.durationMs || Infinity, now.positionMs + Math.max(0, t - now.at)) : now.positionMs;
}

function Live({ session, v }: { session: JoinSession; v: View }) {
  const spot = useSpot(v.now);
  const host = v.hostName ?? "The host";
  const line = v.now ? songLine(v.now, v.now.unreleased) : null;
  return (
    <main className="join join--live">
      <header className="bar">
        <span className="bar__title">Listening with {host}</span>
        <button className="btn btn--quiet" type="button" onClick={() => void session.leave()}>
          Leave
        </button>
      </header>
      {v.phase === "hostGone" && (
        <p className="note" role="status">
          {host} stopped answering. This picks up again if they come back.
        </p>
      )}
      {v.relayTrouble && (
        <p className="note" role="status">
          {v.relayTrouble}
        </p>
      )}
      <section className="card now" aria-label="Playing now">
        <div className={`record ${v.now?.playing ? "record--spin" : ""}`} aria-hidden="true">
          <span className="record__label" />
        </div>
        {v.now && line ? (
          <>
            <h1 className="title">{line.title}</h1>
            <p className="artist">{line.artist}</p>
            {v.now.by && <p className="by">Added by {v.now.by}</p>}
            <div className="progress" role="progressbar" aria-label="Song progress" aria-valuemin={0} aria-valuemax={v.now.durationMs} aria-valuenow={spot}>
              <span style={{ width: v.now.durationMs ? `${(100 * spot) / v.now.durationMs}%` : 0 }} />
            </div>
            <div className="times">
              <span>{clock(spot)}</span>
              <span>{clock(v.now.durationMs)}</span>
            </div>
          </>
        ) : (
          <h1 className="title">Nothing playing yet</h1>
        )}
        <div className="controls">
          <button className="round" type="button" aria-label="Previous" disabled={!v.canControl} onClick={() => void session.control("previous")}>
            <SkipBack size={20} />
          </button>
          <button className="round round--big" type="button" aria-label={v.now?.playing ? "Pause" : "Play"} disabled={!v.canControl} onClick={() => void session.control(v.now?.playing ? "pause" : "play")}>
            {v.now?.playing ? <Pause size={26} /> : <Play size={26} />}
          </button>
          <button className="round" type="button" aria-label="Next" disabled={!v.canControl} onClick={() => void session.control("next")}>
            <SkipForward size={20} />
          </button>
        </div>
        {!v.canControl && <p className="hint">{host} lets others add songs. Playing and skipping are up to them.</p>}
        {v.error && (
          <p className="note note--error" role="alert">
            {v.error}
          </p>
        )}
      </section>
      <AddSongs session={session} host={host} />
      <section className="card" aria-label="Up next">
        <h2 className="heading">Up next</h2>
        {v.queue.length === 0 ? (
          <p className="hint">Nothing queued. Add something above.</p>
        ) : (
          <ol className="rows">
            {v.queue.slice(0, 30).map((q, i) => {
              const l = songLine(q);
              return (
                <li className="row" key={`${q.key}-${i}`}>
                  <span className="row__text">
                    <span className="row__title">{l.title}</span>
                    <span className="row__sub">
                      {l.artist}
                      {q.by ? ` · added by ${q.by}` : ""}
                    </span>
                  </span>
                </li>
              );
            })}
          </ol>
        )}
      </section>
      <section className="card" aria-label="People">
        <h2 className="heading">Here now</h2>
        <ul className="people">
          {v.people.map((p) => (
            <li key={p.id} className="person">
              <Face name={p.name} />
              <span>
                {p.name}
                {p.me ? " (you)" : p.host ? " · host" : p.room ? "" : " · listening elsewhere"}
              </span>
            </li>
          ))}
        </ul>
      </section>
    </main>
  );
}

function AddSongs({ session, host }: { session: JoinSession; host: string }) {
  const [q, setQ] = useState("");
  const [hits, setHits] = useState<Hit[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [added, setAdded] = useState<Set<string>>(new Set());
  const asked = useRef("");
  const search = async () => {
    const text = q.trim();
    if ([...text].length < 2) return;
    asked.current = text;
    setBusy(true);
    setErr(null);
    try {
      const r = await session.find(text);
      if (asked.current === text) setHits(r);
    } catch (e) {
      setErr(e instanceof Error ? e.message : "Couldn't search right now.");
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="card" aria-label="Add songs">
      <h2 className="heading">Add songs</h2>
      <form
        className="search"
        onSubmit={(e) => {
          e.preventDefault();
          void search();
        }}
      >
        <input className="input" type="search" enterKeyHint="search" value={q} onChange={(e) => setQ(e.target.value)} placeholder={`Search ${host}'s music`} aria-label={`Search ${host}'s music`} />
        <button className="btn" type="submit" disabled={busy || [...q.trim()].length < 2}>
          {busy ? "Searching…" : "Search"}
        </button>
      </form>
      {err && (
        <p className="note note--error" role="alert">
          {err}
        </p>
      )}
      {hits && hits.length === 0 && <p className="hint">No songs match "{asked.current}".</p>}
      {hits && hits.length > 0 && (
        <ul className="rows">
          {hits.map((h) => {
            const done = added.has(h.k);
            return (
              <li className="row" key={h.k}>
                <span className="row__text">
                  <span className="row__title">{h.s.n}</span>
                  <span className="row__sub">{h.s.a}</span>
                </span>
                <button
                  className="round round--small"
                  type="button"
                  aria-label={done ? `${h.s.n} added` : `Add ${h.s.n}`}
                  disabled={done}
                  onClick={() => {
                    setAdded((s) => new Set(s).add(h.k));
                    session.add(h).catch(() =>
                      setAdded((s) => {
                        const n = new Set(s);
                        n.delete(h.k);
                        return n;
                      }),
                    );
                  }}
                >
                  {done ? <Check size={18} /> : <Plus size={18} />}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
