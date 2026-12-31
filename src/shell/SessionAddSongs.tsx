/**
 * "Search <host>'s music": find songs in the session host's library and add
 * them to the shared queue. The same panel on the computer (a dialog from
 * the session strip) and the phone (the session sheet). A guest's search goes
 * to the host; the host searches its own library.
 */
import { Check, Plus } from "lucide-react";
import { useRef, useState } from "react";
import { Button } from "../components/Button";
import type { AppError, ListenFound } from "../lib/types";
import { addToSession, findInSession, useSocial } from "../stores/social";

const errText = (e: unknown) => (e && typeof e === "object" && "message" in e ? String((e as AppError).message) : "");

export function SessionAddSongs({ autoFocus = false }: { autoFocus?: boolean }) {
  const host = useSocial((s) => (s.listen.role === "host" ? "your" : `${s.listen.hostName ?? "the host"}'s`));
  const [q, setQ] = useState("");
  const [hits, setHits] = useState<ListenFound[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [added, setAdded] = useState<Set<string>>(new Set());
  const asked = useRef("");
  const ready = [...q.trim()].length >= 2;
  const search = async () => {
    const text = q.trim();
    if ([...text].length < 2) return;
    asked.current = text;
    setBusy(true);
    setErr(null);
    try {
      const r = await findInSession(text);
      if (asked.current === text) setHits(r);
    } catch (e) {
      setErr(errText(e) || "Couldn't search right now. Try again in a moment.");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="session-add">
      <form
        className="session-add__search"
        role="search"
        onSubmit={(e) => {
          e.preventDefault();
          void search();
        }}
      >
        <input
          className="setting-text session-add__input"
          type="search"
          enterKeyHint="search"
          autoFocus={autoFocus}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder={`Search ${host} music`}
          aria-label={`Search ${host} music`}
        />
        <Button className="session-add__go" size="sm" variant="secondary" type="submit" disabled={busy || !ready}>
          {busy ? "Searching…" : "Search"}
        </Button>
      </form>
      {err && (
        <p className="session-add__note session-add__note--error" role="alert">
          {err}
        </p>
      )}
      {hits && hits.length === 0 && <p className="session-add__note">No songs match "{asked.current}".</p>}
      {hits && hits.length > 0 && (
        <ul className="session-add__rows" aria-label="Songs found">
          {hits.map((h) => {
            const done = added.has(h.trackId);
            return (
              <li className="session-add__row" key={h.trackId}>
                <span className="session-add__text">
                  <span className="session-add__title truncate">{h.title}</span>
                  <span className="session-add__sub truncate">{h.artist}</span>
                </span>
                <button
                  type="button"
                  className="session-add__add"
                  aria-label={done ? `${h.title} added` : `Add ${h.title}`}
                  disabled={done}
                  onClick={() => {
                    setAdded((s) => new Set(s).add(h.trackId));
                    void addToSession([h.trackId]).then((ok) => {
                      if (!ok)
                        setAdded((s) => {
                          const n = new Set(s);
                          n.delete(h.trackId);
                          return n;
                        });
                    });
                  }}
                >
                  {done ? <Check size={18} aria-hidden="true" /> : <Plus size={18} aria-hidden="true" />}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
