import { Server } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "../components/Button";
import { Skeleton } from "../components/Skeleton";
import { Switch } from "../components/Switch";
import { backend } from "../lib/backend";
import type { AppError, LibrarySources, Settings, SourceServer } from "../lib/types";
import { updateSettings, useSettings } from "../stores/settings";
import "./library-sources.css";

const HOW: Record<string, string> = { local: "on your network", remote: "over remote access", relay: "through the Plex relay" };

/** "Yours, on your network" / "Shared with you, through the Plex relay" / "Offline". */
export function serverLine(s: SourceServer): string {
  const whose = s.owned ? "Yours" : "Shared with you";
  if (!s.online) return `${whose}, offline`;
  const how = s.connection ? HOW[s.connection] : null;
  return how ? `${whose}, ${how}` : whose;
}

/** The saved entry for a library: `<machine id>/<section id>`. */
const entryOf = (s: SourceServer, id: string) => `${s.machineId}/${id}`;

export interface Sources {
  sources: LibrarySources | null;
  error: string | null;
  load: () => void;
  toggle: (s: SourceServer, id: string, on: boolean) => void;
}

/**
 * Every server and music library the account can reach, owned and shared,
 * and the switch for each library. Asks each server, so it loads when
 * Settings opens; `on` false asks nothing (no Plex account).
 */
export function useLibrarySources(settings: Settings | null, on = true): Sources {
  const [sources, setSources] = useState<LibrarySources | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Only the latest ask counts: an answer that comes after signing out, or after a newer ask, is dropped.
  const ask = useRef(0);
  const load = useCallback(() => {
    const n = ++ask.current;
    setError(null);
    if (!on) return setSources(null);
    backend.librarySources().then(
      (s) => n === ask.current && setSources(s),
      (e: AppError) => n === ask.current && setError(e.message || "Couldn't list your servers."),
    );
  }, [on]);
  useEffect(load, [load]);
  const toggle = (s: SourceServer, id: string, included: boolean) => {
    if (!sources || !settings) return;
    const e = entryOf(s, id);
    const others = settings.libraries.filter((x) => x !== e);
    const next = included ? [...others, e] : others;
    setSources({
      servers: sources.servers.map((x) =>
        x.machineId === s.machineId ? { ...x, libraries: x.libraries.map((l) => (l.id === id ? { ...l, included } : l)) } : x,
      ),
    });
    // A refused change shows what's really included again (updateSettings says why).
    void updateSettings({ libraries: next }).then(() => {
      const now = useSettings.getState().settings?.libraries ?? [];
      if (now.length !== next.length || now.some((x, i) => x !== next[i])) load();
    });
  };
  return { sources, error, load, toggle };
}

/** Why the libraries can't be listed, with Try again. */
export function SourcesError({ error, load }: Pick<Sources, "load"> & { error: string }) {
  return (
    <p className="integration-state is-error" role="alert">
      {error}{" "}
      <Button size="sm" variant="ghost" onClick={load}>
        Try again
      </Button>
    </p>
  );
}

/** A server's music libraries, each with its switch; the main one is always in. */
export function SourceLibs({ server: s, toggle }: { server: SourceServer; toggle: Sources["toggle"] }) {
  if (s.libraries.length === 0) return <p className="library-source__empty">{s.online ? "No music libraries." : "Its libraries show when it's back online."}</p>;
  return (
    <ul className="library-source__libs">
      {s.libraries.map((l) => (
        <li key={l.id} className="library-lib">
          <span className="library-lib__title truncate">{l.title}</span>
          {l.main && <span className="library-lib__note">Main library</span>}
          <Switch checked={l.included} disabled={l.main} label={`Include ${l.title} on ${s.name}`} onChange={(on) => toggle(s, l.id, on)} />
        </li>
      ))}
    </ul>
  );
}

/** One of the account's servers and its libraries. */
export function SourceItem({ server: s, toggle }: { server: SourceServer; toggle: Sources["toggle"] }) {
  return (
    <li className="library-source" data-server={s.tag}>
      <div className="library-source__head">
        <Server size={20} aria-hidden="true" />
        <span className="library-source__name truncate">{s.name}</span>
        {s.current && <span className="library-source__badge">Connected</span>}
        <span className={`library-source__state ${s.online ? "is-online" : ""}`}>{serverLine(s)}</span>
      </div>
      <SourceLibs server={s} toggle={toggle} />
    </li>
  );
}

/** The account's servers with their libraries, for the first-run guide. Settings lists them with every other server (ServerList). */
export function LibrarySourceList({ settings }: { settings: Settings | null }) {
  const { sources, error, load, toggle } = useLibrarySources(settings);
  if (error) return <SourcesError error={error} load={load} />;
  if (!sources || !settings) {
    return (
      <div className="library-sources" aria-busy="true">
        <Skeleton width="100%" height={56} />
        <Skeleton width="100%" height={56} />
      </div>
    );
  }
  return (
    <ul className="library-sources" aria-label="Servers and libraries">
      {sources.servers.map((s) => (
        <SourceItem key={s.machineId} server={s} toggle={toggle} />
      ))}
    </ul>
  );
}
