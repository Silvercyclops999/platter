import { Server } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Button } from "../components/Button";
import { Dialog } from "../components/Dialog";
import { Skeleton } from "../components/Skeleton";
import { Switch } from "../components/Switch";
import { backend } from "../lib/backend";
import type { AppError, SavedServer, ServerLibrary, ServerState, SourceServer, SubsonicCheck } from "../lib/types";
import { useApp } from "../stores/app";
import { useSettings } from "../stores/settings";
import { useToasts } from "../stores/toasts";
import { useUi } from "../stores/ui";
import { AddServerFlow, type AddressKind, CANT_TELL, InsecureConsent, SameServerConsent, isDowngrade } from "./AddServer";
import { SourceItem, SourceLibs, SourcesError, type Sources, serverLine as sourceLine, useLibrarySources } from "./LibrarySourceSettings";
import "./add-server.css";
import "./library-sources.css";

const KIND: Record<SavedServer["kind"], string> = { plex: "Plex", jellyfin: "Jellyfin", subsonic: "Subsonic" };
const STATE: Record<ServerState, string> = { unknown: "Connecting", online: "Online", offline: "Offline", signInAgain: "Sign in again" };

const toastError = (e: unknown, fallback: string) =>
  useToasts.getState().push({ kind: "error", message: (e as AppError)?.message || fallback }, 6000);

/** "Jellyfin, signed in as me" / "Plex". */
export function serverLine(s: SavedServer): string {
  return s.user ? `${KIND[s.kind]}, signed in as ${s.user}` : KIND[s.kind];
}

function Libraries({ server }: { server: SavedServer }) {
  const [libs, setLibs] = useState<ServerLibrary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    backend.serverLibraries(server.tag).then(
      (l) => alive && setLibs(l),
      (e: AppError) => alive && setError(e.message || "Couldn't list this server's libraries."),
    );
    return () => {
      alive = false;
    };
  }, [server.tag]);
  if (error) return <p className="server-row__note">{error}</p>;
  if (!libs) return <Skeleton width="60%" height={20} />;
  if (libs.length === 0) return <p className="server-row__note">No music libraries.</p>;
  const toggle = (id: string, on: boolean) => {
    const next = libs.map((l) => (l.id === id ? { ...l, included: on } : l));
    const ids = next.filter((l) => l.included).map((l) => l.id);
    const prev = libs;
    setLibs(next);
    backend.serverLibrariesSet(server.tag, ids.length === next.length ? null : ids).catch((e) => {
      setLibs(prev);
      toastError(e, "Couldn't change the libraries.");
    });
  };
  return (
    <ul className="library-source__libs" aria-label={`Libraries on ${server.name}`}>
      {libs.map((l) => (
        <li key={l.id} className="library-lib">
          <span className="library-lib__title truncate">{l.title}</span>
          <Switch checked={l.included} label={`Include ${l.title} on ${server.name}`} onChange={(on) => toggle(l.id, on)} />
        </li>
      ))}
    </ul>
  );
}

/**
 * A Subsonic server at a new address (https now, another port, a proxy in
 * front of it). The address is checked first; then the API key or password
 * is typed again, because the saved one never goes to a new address. The
 * core checks it's the same server, so its songs, downloads, likes and
 * history stay.
 */
function EditAddress({ server, onDone, onCancel }: { server: SavedServer; onDone: () => void; onCancel: () => void }) {
  const [url, setUrl] = useState(server.url ?? "");
  const [checked, setChecked] = useState<SubsonicCheck | null>(null);
  const [useKey, setUseKey] = useState(true);
  const [apiKey, setApiKey] = useState("");
  const [user, setUser] = useState(server.user ?? "");
  const [password, setPassword] = useState("");
  const [allowInsecure, setAllowInsecure] = useState(false);
  const [sameServer, setSameServer] = useState(false);
  const [unsure, setUnsure] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const first = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (checked) first.current?.focus();
  }, [checked, useKey]);

  const check = async () => {
    setBusy(true);
    setError(null);
    try {
      const c = await backend.subsonicCheck(url.trim());
      if (c.url === server.url) {
        onDone();
        return;
      }
      setUrl(c.url);
      setUseKey(c.apiKeys);
      setAllowInsecure(false);
      setSameServer(false);
      setUnsure(false);
      setChecked(c);
    } catch (e) {
      setError((e as AppError)?.message || "Platter couldn't check that address.");
    } finally {
      setBusy(false);
    }
  };

  const save = async () => {
    if (!checked) return;
    setBusy(true);
    setError(null);
    try {
      const creds = useKey ? { apiKey } : { user, password };
      await backend.subsonicChangeAddress(server.tag, checked.url, creds, { allowInsecure, sameServer });
      setApiKey("");
      setPassword("");
      onDone();
    } catch (e) {
      const m = (e as AppError)?.message || "Couldn't change the address.";
      if (m === CANT_TELL) setUnsure(true);
      setError(m);
    } finally {
      setBusy(false);
    }
  };

  const errorLine = error && (
    <p className="add-server__error" id={`${id}-err`} role="alert">
      {error}
    </p>
  );

  if (checked) {
    const downgrade = isDowngrade(server.url, checked.url);
    const consented = (!checked.insecure && !downgrade) || allowInsecure;
    const ready = (useKey ? !!apiKey.trim() : !!user.trim() && !!password) && consented && (!unsure || sameServer);
    return (
      <form
        className="add-server"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready && !busy) void save();
        }}
      >
        <p className="add-server__hint">
          Platter doesn't send this server's saved {useKey ? "API key" : "password"} to a new address. Type it again for {checked.url}.
        </p>
        <InsecureConsent insecure={checked.insecure} downgrade={downgrade} checked={allowInsecure} onChange={setAllowInsecure} />
        {useKey ? (
          <div>
            <label className="add-server__label" htmlFor={`${id}-key`}>
              API key
            </label>
            <input
              ref={first}
              id={`${id}-key`}
              className="add-server__input"
              type="password"
              autoComplete="off"
              spellCheck={false}
              value={apiKey}
              aria-invalid={error ? true : undefined}
              aria-describedby={error ? `${id}-err` : undefined}
              onChange={(e) => setApiKey(e.target.value)}
            />
          </div>
        ) : (
          <>
            <div>
              <label className="add-server__label" htmlFor={`${id}-user`}>
                User name
              </label>
              <input
                id={`${id}-user`}
                className="add-server__input"
                type="text"
                autoComplete="username"
                spellCheck={false}
                value={user}
                onChange={(e) => setUser(e.target.value)}
              />
            </div>
            <div>
              <label className="add-server__label" htmlFor={`${id}-pw`}>
                Password
              </label>
              <input
                ref={first}
                id={`${id}-pw`}
                className="add-server__input"
                type="password"
                autoComplete="current-password"
                value={password}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? `${id}-err` : undefined}
                onChange={(e) => setPassword(e.target.value)}
              />
            </div>
          </>
        )}
        {errorLine}
        {unsure && <SameServerConsent checked={sameServer} onChange={setSameServer} />}
        <div className="add-server__actions">
          {checked.apiKeys && (
            <Button
              variant="ghost"
              type="button"
              onClick={() => {
                setError(null);
                setUseKey(!useKey);
              }}
            >
              {useKey ? "Use a password instead" : "Use an API key instead"}
            </Button>
          )}
          <Button variant="secondary" type="button" onClick={onCancel}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" disabled={!ready || busy}>
            {busy ? "Checking…" : "Save"}
          </Button>
        </div>
      </form>
    );
  }

  return (
    <form
      className="add-server"
      onSubmit={(e) => {
        e.preventDefault();
        if (url.trim() && !busy) void check();
      }}
    >
      <div>
        <label className="add-server__label" htmlFor={`${id}-url`}>
          Server address
        </label>
        <input
          id={`${id}-url`}
          className="add-server__input"
          type="text"
          inputMode="url"
          autoComplete="url"
          spellCheck={false}
          value={url}
          autoFocus
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? `${id}-err` : `${id}-hint`}
          onChange={(e) => setUrl(e.target.value)}
        />
      </div>
      <p className="add-server__hint" id={`${id}-hint`}>
        Use this when the same server moved: https instead of http, another port, or a proxy in front of it. Its songs, downloads,
        likes and history stay as they are.
      </p>
      {errorLine}
      <div className="add-server__actions">
        <Button variant="ghost" type="button" onClick={onCancel}>
          Cancel
        </Button>
        <Button variant="primary" type="submit" disabled={!url.trim() || busy}>
          {busy ? "Checking…" : "Continue"}
        </Button>
      </div>
    </form>
  );
}

function ServerRow({
  s,
  only,
  source,
  toggleLibrary,
  onSignInAgain,
  onEditAddress,
  onRemove,
}: {
  s: SavedServer;
  /** The one server there is: nothing to be primary over. */
  only: boolean;
  /** What the Plex account says about it: how it's reached and its libraries. */
  source?: SourceServer;
  toggleLibrary: Sources["toggle"];
  onSignInAgain: () => void;
  onEditAddress: () => void;
  onRemove: () => void;
}) {
  const byAddress = s.kind !== "plex";
  return (
    <li className="library-source" data-server={s.tag}>
      <div className="library-source__head">
        <Server size={20} aria-hidden="true" />
        <span className="library-source__name truncate">{s.name}</span>
        {s.primary && !only && <span className="library-source__badge">Primary</span>}
        {source && <span className={`library-source__state ${source.online ? "is-online" : ""}`}>{sourceLine(source)}</span>}
        {s.state && (
          <span className={`library-source__state server-row__state ${s.state === "online" ? "is-online" : ""} ${s.state === "signInAgain" ? "is-warning" : ""}`}>
            {STATE[s.state]}
          </span>
        )}
      </div>
      {!source && <p className="server-row__note">{serverLine(s)}</p>}
      {byAddress && !s.canTranscode && <p className="server-row__note">This account can't have songs converted, so they always play as they are.</p>}
      {byAddress && !s.canDownload && <p className="server-row__note">This account can't download songs. The server's owner can allow it.</p>}
      {byAddress && <Libraries server={s} />}
      {source && <SourceLibs server={source} toggle={toggleLibrary} />}
      <div className="server-row__actions">
        {!s.primary && (
          <Button size="sm" onClick={() => backend.serverSetPrimary(s.tag).catch((e) => toastError(e, "Couldn't change the primary server."))}>
            Make primary
          </Button>
        )}
        {byAddress && s.state === "signInAgain" && (
          <Button size="sm" variant="primary" onClick={onSignInAgain}>
            Sign in again
          </Button>
        )}
        {s.kind === "subsonic" && (
          <Button size="sm" variant="ghost" onClick={onEditAddress}>
            Edit address
          </Button>
        )}
        {byAddress && (
          <Button size="sm" variant="ghost" onClick={onRemove}>
            Remove
          </Button>
        )}
      </div>
    </li>
  );
}

/**
 * Settings: every music server in one list, each with its libraries: the
 * ones Platter is signed in to, then the Plex account's others (owned and
 * shared). Add one (Plex, Jellyfin or Subsonic), choose the primary server,
 * pick libraries, sign in again or remove one.
 */
export function ServerList() {
  const servers = useApp((s) => s.servers);
  const plexSignedIn = useApp((s) => s.auth?.state === "signedIn");
  const settings = useSettings((x) => x.settings);
  const { sources, error, load, toggle } = useLibrarySources(settings, !!servers?.some((s) => s.kind === "plex"));
  const plexCount = servers?.filter((s) => s.kind === "plex").length ?? 0;
  /** The account's entry for a saved Plex server: by its tag, or the connected one when there's only one it could be. */
  const sourceOf = (s: SavedServer) => (s.kind === "plex" ? (sources?.servers.find((x) => x.tag === s.tag) ?? (plexCount === 1 ? sources?.servers.find((x) => x.current) : undefined)) : undefined);
  const mine = new Set(servers?.map((s) => sourceOf(s)?.machineId));
  const others = sources?.servers.filter((x) => !mine.has(x.machineId)) ?? [];
  const [adding, setAdding] = useState<{ url?: string; kind?: AddressKind; tag?: string } | null>(null);
  const [editing, setEditing] = useState<SavedServer | null>(null);
  const [removing, setRemoving] = useState<SavedServer | null>(null);
  const reload = useCallback(() => {
    backend.serversSaved().then((l) => useApp.getState().setServers(l), () => {});
  }, []);
  useEffect(reload, [reload]);

  const done = () => {
    setAdding(null);
    reload();
  };

  return (
    <>
      {!servers ? (
        <div className="server-rows" aria-busy="true">
          <Skeleton width="100%" height={56} />
        </div>
      ) : (
        <ul className="server-rows" aria-label="Music servers">
          {servers.map((s) => (
            <ServerRow
              key={s.tag}
              s={s}
              only={servers.length === 1 && others.length === 0}
              source={sourceOf(s)}
              toggleLibrary={toggle}
              onSignInAgain={() => setAdding({ url: s.url ?? undefined, kind: s.kind === "subsonic" ? "subsonic" : "jellyfin", tag: s.tag })}
              onEditAddress={() => setEditing(s)}
              onRemove={() => setRemoving(s)}
            />
          ))}
          {others.map((x) => (
            <SourceItem key={x.machineId} server={x} toggle={toggle} />
          ))}
        </ul>
      )}
      {plexCount > 0 && !sources && !error && (
        <div className="server-rows" aria-busy="true">
          <Skeleton width="100%" height={56} />
        </div>
      )}
      {error && <SourcesError error={error} load={load} />}
      <div className="server-row__actions" style={{ paddingLeft: 0, marginTop: "var(--space-2)" }}>
        <Button size="sm" onClick={() => setAdding({})}>
          Add a server
        </Button>
      </div>
      <Dialog open={!!adding} onClose={() => setAdding(null)} label={adding?.url ? "Sign in again" : "Add a server"} className="confirm">
        <h2 className="confirm__title">{adding?.url ? "Sign in again" : "Add a server"}</h2>
        {adding && (
          <AddServerFlow
            choose={!adding.url}
            url={adding.url}
            kind={adding.kind}
            tag={adding.tag}
            plexSignedIn={plexSignedIn}
            onPlex={() => {
              setAdding(null);
              useUi.getState().setSignInOpen(true);
            }}
            onDone={done}
            onCancel={() => setAdding(null)}
          />
        )}
      </Dialog>
      <Dialog open={!!editing} onClose={() => setEditing(null)} label={`Edit the address of ${editing?.name ?? ""}`} className="confirm">
        <h2 className="confirm__title">Edit address</h2>
        {editing && (
          <EditAddress
            server={editing}
            onCancel={() => setEditing(null)}
            onDone={() => {
              setEditing(null);
              reload();
            }}
          />
        )}
      </Dialog>
      <Dialog open={!!removing} onClose={() => setRemoving(null)} label={`Remove ${removing?.name ?? ""}`} className="confirm">
        <h2 className="confirm__title">Remove {removing?.name}?</h2>
        <p className="confirm__body">
          Its music leaves your library on this computer, along with songs downloaded from it. Nothing changes on the server.
        </p>
        <div className="confirm__actions">
          <Button variant="ghost" onClick={() => setRemoving(null)}>
            Cancel
          </Button>
          <Button
            variant="primary"
            onClick={() => {
              const s = removing;
              setRemoving(null);
              if (s) backend.serverRemove(s.tag).then(reload, (e) => toastError(e, "Couldn't remove the server."));
            }}
          >
            Remove
          </Button>
        </div>
      </Dialog>
    </>
  );
}
