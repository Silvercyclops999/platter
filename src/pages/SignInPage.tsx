import { Server } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "../components/Button";
import { Skeleton } from "../components/Skeleton";
import { backend } from "../lib/backend";
import type { AppError, PinInfo, ServerInfo } from "../lib/types";
import { useApp } from "../stores/app";
import { Logo } from "../shell/Logo";
import { WindowBar } from "../shell/TopBar";
import { useUi } from "../stores/ui";
import { AddServerFlow, type AddressKind } from "./AddServer";
import { serverNote, serverOrder, signInStartError } from "../lib/serverList";

/** Welcome screen: Sign in with Plex → PIN code → waiting / cancel, or add a Jellyfin, Navidrome or other Subsonic server. */
export function SignInPage({ onBack }: { onBack?: () => void } = {}) {
  const auth = useApp((s) => s.auth);
  const [other, setOther] = useState<AddressKind | null>(null);
  // Jellyfin and Navidrome sit behind one quiet button, under Plex.
  const [others, setOthers] = useState(false);
  const [pin, setPin] = useState<PinInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const pending = auth?.state === "pending" || !!pin;

  useEffect(() => {
    if (auth?.state === "signedOut") setPin(null);
  }, [auth?.state]);

  const start = async () => {
    setBusy(true);
    setError(null);
    try {
      setPin(await backend.authStart());
    } catch (e) {
      setError(signInStartError(e));
    } finally {
      setBusy(false);
    }
  };
  const cancel = async () => {
    setPin(null);
    await backend.authCancel().catch(() => {});
  };

  return (
    <div className="welcome">
      <WindowBar />
      <div className="welcome__panel" role="main">
        <Logo size={64} />
        <h1 className="welcome__title">{auth?.reauthRequired ? "Sign in again" : onBack ? "Sign in with Plex" : "Welcome to Platter"}</h1>
        {other ? (
          <>
            <p className="welcome__lead">
              {other === "jellyfin"
                ? "Add your Jellyfin server. You'll approve Platter with a code, or sign in with your password."
                : "Add your Navidrome or other Subsonic server. You'll sign in with an API key, or your user name and password."}
            </p>
            <AddServerFlow
              key={other}
              kind={other}
              onDone={() => {
                useUi.getState().setSignInOpen(false);
                void backend.serversSaved().then((l) => useApp.getState().setServers(l), () => {});
              }}
              onCancel={() => setOther(null)}
            />
          </>
        ) : !pending ? (
          <>
            <p className="welcome__lead">
              {auth?.reauthRequired
                ? "Plex asked you to sign in again. Music saved on this computer keeps playing in the meantime."
                : onBack
                  ? "Add your Plex music next to the servers you already have."
                  : "Your music library, beautifully played. Sign in with Plex and it's all here."}
            </p>
            <Button variant="primary" size="lg" onClick={start} disabled={busy} autoFocus>
              Sign in with Plex
            </Button>
            {!onBack && !others && (
              <Button variant="ghost" onClick={() => setOthers(true)}>
                Use another server
              </Button>
            )}
            {!onBack && others && (
              <Button variant="secondary" size="lg" onClick={() => setOther("jellyfin")} autoFocus>
                Use a Jellyfin server
              </Button>
            )}
            {!onBack && others && (
              <Button variant="secondary" size="lg" onClick={() => setOther("subsonic")}>
                Use Navidrome or another Subsonic server
              </Button>
            )}
            {onBack && (
              <Button variant="ghost" onClick={onBack}>
                Not now
              </Button>
            )}
            <p className="welcome__fine">With Plex, Platter never sees your password: you approve this device on plex.tv.</p>
          </>
        ) : (
          <>
            <p className="welcome__lead">
              {pin?.opened === false
                ? "Platter couldn't open your browser. Copy the sign-in link, open it in your browser, and approve Platter there."
                : "We opened plex.tv in your browser. Sign in there and approve Platter."}
            </p>
            <p className="welcome__waiting" role="status">
              <span className="welcome__pulse" aria-hidden="true" />
              Waiting for you to approve Platter on plex.tv…
            </p>
            {/* Secure PINs are long and already in the sign-in link; only a
                short code is ever typed, and only if plex.tv asks for it. */}
            {(!pin || pin.code.length <= 8) && (
              <p className="welcome__fine">
                If plex.tv asks for a code, it's{" "}
                <span className="welcome__code-inline" aria-label={pin ? `Code ${pin.code.split("").join(" ")}` : "Code loading"}>
                  {pin ? pin.code : <Skeleton width={64} height={18} />}
                </span>
              </p>
            )}
            <div className="welcome__actions">
              {pin && (
                <Button variant="ghost" onClick={() => navigator.clipboard?.writeText(pin.authUrl)}>
                  Copy sign-in link
                </Button>
              )}
              <Button variant="secondary" onClick={cancel}>
                Cancel
              </Button>
            </div>
          </>
        )}
        {(error ?? (!pending && !other ? auth?.signInError : null)) && (
          <p className="welcome__error" role="alert">
            {error ?? auth?.signInError}
          </p>
        )}
      </div>
    </div>
  );
}

/** Shown when signed in but several servers are available. */
export function ServerPickPage() {
  const accessRemoved = useApp((s) => s.health?.banner?.kind === "accessRemoved");
  const [servers, setServers] = useState<ServerInfo[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    backend.serversList().then((l) => setServers(serverOrder(l)), (e: AppError) => setErr(e.message));
  }, []);
  const noneOnline = !!servers && servers.length > 0 && !servers.some((s) => s.online);
  const [looking, setLooking] = useState(false);
  const lookAgain = () => {
    setLooking(true);
    setErr(null);
    backend
      .serverCheckNow()
      .then(() => backend.serversList())
      .then((l) => setServers(serverOrder(l)), (e: AppError) => setErr(e.message))
      .finally(() => setLooking(false));
  };
  return (
    <div className="welcome">
      <WindowBar />
      <div className="welcome__panel" role="main">
        <Logo size={48} />
        <h1 className="welcome__title">Choose your server</h1>
        <p className="welcome__lead">
          {accessRemoved
            ? "You no longer have access to this server. Pick another one."
            : noneOnline
              ? "None of your Plex servers can be reached right now. Turn on the computer that runs Plex, and it shows up here."
              : "Pick the Plex server that has your music. You can change it later in Settings."}
        </p>
        <ul className="server-list">
          {servers
            ? servers.map((s) => (
                <li key={s.machineId}>
                  <button
                    type="button"
                    className="server-item"
                    disabled={!s.online}
                    onClick={() => backend.serverSelect(s.machineId).catch((e: AppError) => setErr(e.message))}
                  >
                    <Server size={20} aria-hidden="true" />
                    <span className="server-item__text">
                      <span className="server-item__name">{s.name}</span>
                      <span className="server-item__note">{serverNote(s)}</span>
                    </span>
                    <span className={`server-item__state ${s.online ? "is-online" : ""}`}>{s.online ? "Online" : "Offline"}</span>
                  </button>
                </li>
              ))
            : [0, 1].map((i) => (
                <li key={i}>
                  <Skeleton height={56} radius="card" />
                </li>
              ))}
        </ul>
        {noneOnline && (
          <Button variant="secondary" onClick={lookAgain} disabled={looking}>
            {looking ? "Looking…" : "Look again"}
          </Button>
        )}
        {err && (
          <p className="welcome__error" role="alert">
            {err}
          </p>
        )}
      </div>
    </div>
  );
}
