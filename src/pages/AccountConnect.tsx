/**
 * Connect your account: the import source that reads the user's liked
 * songs, saved albums, playlists and followed artists through the streaming service's Web
 * API with their own developer app. The card on the import page and the setup block in Settings share
 * the state and the buttons here. Every network step happens in the core;
 * the sign-in opens in the system browser.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "../components/Button";
import { Skeleton } from "../components/Skeleton";
import { Switch } from "../components/Switch";
import { backend } from "../lib/backend";
import { useDomId } from "../lib/domId";
import type { AccountStatus } from "../lib/importTypes";
import { ACCOUNT_TEXT, CONNECT_PAGE } from "../lib/importStrings";
import { nav } from "../stores/router";
import { copyLink } from "../stores/share";
import { updateSettings, useSettings } from "../stores/settings";
import { toast } from "../stores/toasts";
import { failText } from "../lib/errorText";
import { importChanged } from "./importShared";
import "./artist-info-settings.css";
import "./library-import.css";

export const ACCOUNT_SOURCE = "streaming-account";

function day(ms: number): string {
  return new Date(ms).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
  });
}

function clock(ms: number): string {
  return new Date(ms).toLocaleTimeString(undefined, {
    hour: "numeric",
    minute: "2-digit",
  });
}

export interface AccountControls {
  status: AccountStatus | null;
  signIn: () => Promise<void>;
  read: () => Promise<void>;
  cancel: () => Promise<void>;
  signOut: () => Promise<void>;
  /** True when it was kept (or removed). */
  setClientId: (id: string | null) => Promise<boolean>;
}

/** The connection's state, loaded once and kept current by the core's events. */
export function useAccount(): AccountControls {
  const [status, setStatus] = useState<AccountStatus | null>(null);
  const sources = useSettings((s) => s.settings?.importSources.join());
  const last = useRef<AccountStatus | null>(null);
  const take = useCallback((s: AccountStatus) => {
    // A read that just finished changed the import: open screens load again.
    const was = last.current;
    if (was && ((was.state === "reading" && s.state !== "reading") || was.lastRead !== s.lastRead)) importChanged();
    last.current = s;
    setStatus(s);
  }, []);
  useEffect(() => {
    let alive = true;
    backend.streamingAccountStatus().then(
      (s) => alive && take(s),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [sources, take]);
  useEffect(() => {
    let alive = true;
    const un = backend.listen(
      "streaming-account://status",
      (s) => alive && take(s),
    );
    return () => {
      alive = false;
      void un.then((f) => f());
    };
  }, [take]);
  const run = (f: () => Promise<AccountStatus>, fail: string) => async () => {
    try {
      take(await f());
    } catch (e) {
      toast.error(failText(fail, e));
    }
  };
  return {
    status,
    signIn: run(
      () => backend.streamingAccountSignIn(),
      "Couldn't start signing in",
    ),
    read: run(
      () => backend.streamingAccountRead(),
      "Couldn't read your account",
    ),
    cancel: run(() => backend.streamingAccountCancel(), "Couldn't stop"),
    signOut: run(() => backend.streamingAccountSignOut(), "Couldn't sign out"),
    setClientId: async (id) => {
      try {
        take(await backend.streamingAccountClientIdSet(id));
        if (!id) toast.info("Client ID removed");
        return true;
      } catch (e) {
        toast.error(failText("Couldn't save the Client ID", e));
        return false;
      }
    },
  };
}

/** Where it stands, in a sentence or two. */
export function accountLine(s: AccountStatus): string {
  switch (s.state) {
    case "notSetUp":
      return "Not connected yet.";
    case "signedOut":
      return "Not connected.";
    case "signingIn":
      return "Finish signing in in your browser. Platter waits here.";
    case "reading":
      return s.total
        ? `Reading your account: ${s.done.toLocaleString()} of ${s.total.toLocaleString()} playlists.`
        : "Reading your account.";
    case "connected": {
      const who = s.name ? `Connected as ${s.name}.` : "Connected.";
      const when = s.lastRead
        ? ` Last read ${day(s.lastRead)}, ${clock(s.lastRead)}.`
        : s.server
          ? " Your server is reading your music. It shows up here when it's done."
          : " Your music hasn't been read yet.";
      const kept = s.server?.keeps && !s.server.silentSince ? " Your server keeps it in step, so this can be closed." : "";
      const more = s.moreAccess ? " Sign in again to bring your liked songs, saved albums and followed artists too." : "";
      return `${who}${when}${kept}${more}${s.message ? ` ${s.message}` : ""}`;
    }
    case "refused":
      return s.message ?? "The service refused the sign-in. Try again.";
    case "expired":
      return "Your sign-in ran out (the service ends them after a while). Sign in again to keep your music in step.";
    case "rateLimited":
      return s.retryAt
        ? `The service asked Platter to slow down. Try again after ${clock(s.retryAt)}.`
        : "The service asked Platter to slow down. Try again in a few minutes.";
    case "offline":
      return s.message ?? "You're offline.";
  }
}

/** Something about the server that keeps it in step, or could. */
export function serverLine(s: AccountStatus): string | null {
  if (s.server?.silentSince) return `Your server hasn't been heard from since ${day(s.server.silentSince)}. New music in your account waits until it's back on. If it's gone for good, unpair it in Settings > Bridge.`;
  if (s.serverSaid) return `Kept in step only while Platter is open here. ${s.serverSaid}`;
  return null;
}

/** The followed artists Platter couldn't be sure of. */
export function unmatchedLine(s: AccountStatus): string | null {
  if (!s.unmatched.length) return null;
  const shown = s.unmatched.slice(0, 8);
  const rest = s.unmatched.length - shown.length;
  return `Couldn't tell who these artists you follow are, so they're not followed here: ${shown.join(", ")}${rest ? ` and ${rest.toLocaleString()} more` : ""}. You can follow them yourself from their pages.`;
}

/** The buttons for each state. */
export function AccountButtons({
  a,
  inSettings,
}: {
  a: AccountControls;
  inSettings?: boolean;
}) {
  const s = a.status;
  if (!s) return <Skeleton width={160} height={32} radius="pill" />;
  const signOut = (
    <Button size="sm" variant="ghost" onClick={() => void a.signOut()}>
      Sign out
    </Button>
  );
  switch (s.state) {
    case "notSetUp":
      return inSettings ? null : (
        <Button
          size="sm"
          onClick={() => nav.go({ name: "settings", page: "libraryImport" })}
        >
          Connect
        </Button>
      );
    case "signedOut":
      return (
        <Button size="sm" variant="primary" onClick={() => void a.signIn()}>
          Connect your account
        </Button>
      );
    case "signingIn":
    case "reading":
      return (
        <Button size="sm" onClick={() => void a.cancel()}>
          Stop
        </Button>
      );
    case "connected":
      return (
        <>
          {s.moreAccess && (
            <Button size="sm" variant="primary" onClick={() => void a.signIn()}>
              Sign in again
            </Button>
          )}
          <Button size="sm" onClick={() => void a.read()}>
            Read now
          </Button>
          {signOut}
        </>
      );
    case "refused":
      return (
        <Button size="sm" onClick={() => void a.signIn()}>
          Try again
        </Button>
      );
    case "expired":
      return (
        <Button size="sm" variant="primary" onClick={() => void a.signIn()}>
          Sign in again
        </Button>
      );
    case "rateLimited":
      return (
        <>
          <Button size="sm" disabled>
            Read now
          </Button>
          {signOut}
        </>
      );
    case "offline":
      return (
        <>
          <Button size="sm" onClick={() => void a.read()}>
            Try again
          </Button>
          {signOut}
        </>
      );
  }
}

/** The card on the import page, beside the reports. */
export function AccountCard() {
  const a = useAccount();
  const s = a.status;
  const alert =
    s && ["refused", "expired", "rateLimited", "offline"].includes(s.state);
  return (
    <article
      className="import-account"
      aria-labelledby="import-account-h"
      data-testid="account-card"
    >
      <div className="import-account__text">
        <h2 id="import-account-h" className="import-account__title">
          {s && s.name && ["connected", "reading", "rateLimited", "offline"].includes(s.state) ? `Your ${ACCOUNT_TEXT.service} account` : `Connect your ${ACCOUNT_TEXT.service} account`}
        </h2>
        <p className="import-account__brings">{ACCOUNT_TEXT.brings}</p>
        <p className="import-account__cant">{ACCOUNT_TEXT.cant}</p>
        {s ? (
          <p
            className={`import-account__state${alert ? " import-account__state--alert" : ""}`}
            role={alert ? "alert" : "status"}
            data-state={s.state}
          >
            {accountLine(s)}
          </p>
        ) : (
          <Skeleton width="60%" height={16} />
        )}
        {s && serverLine(s) && (
          <p className="import-account__state import-account__state--alert" role="status">
            {serverLine(s)}
          </p>
        )}
        {s && unmatchedLine(s) && <p className="import-account__cant">{unmatchedLine(s)}</p>}
      </div>
      <div className="import-account__actions">
        <AccountButtons a={a} />
      </div>
    </article>
  );
}

/** What was pasted: the Client ID in it, or what it is instead. */
export function readClientId(text: string): { id: string } | { why: string; part?: boolean } {
  const t = text.trim();
  if (/secret/i.test(t)) return { why: "That's the Client secret. Platter never needs it. Copy the Client ID above it." };
  // On its own, after its label, or in the address of the app's page.
  const found = [...new Set(t.match(/(?<![0-9a-z])[0-9a-f]{32}(?![0-9a-z])/gi) ?? [])];
  if (found.length === 1) return { id: found[0] };
  if (/^https?:\/\//i.test(t) || /^[\w-]+(\.[\w-]+)+\//.test(t))
    return { why: "That's a page address. The Client ID is on your app's page: 32 letters and digits." };
  if (/^[0-9a-z]+$/i.test(t) && t.length < 32) return { part: true, why: `A Client ID is 32 letters and digits. This has ${t.length}, so some of it is missing.` };
  return { why: "That isn't a Client ID. It's 32 letters and digits, on your app's page." };
}

const open = (url: string) => void backend.importOpenLink(url).catch((e) => toast.error(failText("Couldn't open the page", e)));

/**
 * Connecting, before there's a Client ID. One button opens the page where
 * the developer app is made; under it are the values to paste, in the
 * form's order, and one field for the Client ID that comes back. A good
 * one is kept as soon as it's pasted and the sign-in opens.
 */
function ConnectSteps({ a, zip, onKept }: { a: AccountControls; zip: boolean; onKept: () => void }) {
  const id = useDomId();
  const [started, setStarted] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  /** Typed by hand it's too short until the end: said once they leave the field. */
  const [left, setLeft] = useState(false);
  const uri = a.status?.redirectUri ?? "http://127.0.0.1:8000/callback";
  const got = text.trim() ? readClientId(text) : null;
  const why = got && "why" in got && (!got.part || left) ? got.why : null;
  const start = () => {
    setStarted(true);
    open(CONNECT_PAGE);
  };
  const change = (v: string) => {
    setText(v);
    const r = readClientId(v);
    if (busy || !("id" in r)) return;
    setBusy(true);
    void a.setClientId(r.id).then((ok) => {
      setBusy(false);
      if (!ok) return;
      onKept();
      void a.signIn();
    });
  };
  return (
    <div className="connect" data-testid="account-connect">
      <p className="connect__needs">{ACCOUNT_TEXT.needs}{zip && ` ${ACCOUNT_TEXT.noPlan}`}</p>
      <div className="connect__start">
        <Button variant={started ? "secondary" : "primary"} onClick={start}>
          {started ? "Open the page again" : "Connect"}
        </Button>
        {zip && (
          <Button variant="ghost" onClick={() => open(ACCOUNT_TEXT.zip.url)}>
            {ACCOUNT_TEXT.zip.label}
          </Button>
        )}
      </div>
      {started && (
        <ol className="connect__steps">
          <li>
            <p className="connect__step">Fill in the page that opened with these.</p>
            <dl className="connect__values">
              {[...ACCOUNT_TEXT.form, { label: "Redirect URI", value: uri }].map((f) => (
                <div key={f.label} className="connect__value">
                  <dt>{f.label}</dt>
                  <dd>{f.value}</dd>
                  <Button size="sm" variant="ghost" aria-label={`Copy ${f.label}`} onClick={() => void copyLink(f.value, `${f.label} copied`)}>
                    Copy
                  </Button>
                </div>
              ))}
            </dl>
            <p className="connect__hint">Leave the website empty, tick Web API and the terms, then choose Save.</p>
          </li>
          <li>
            <label className="connect__step" htmlFor={`${id}-cid`}>
              Paste the Client ID it shows you
            </label>
            <input
              id={`${id}-cid`}
              type="text"
              className="setting-text connect__field"
              value={text}
              placeholder="Client ID"
              spellCheck={false}
              autoComplete="off"
              autoCapitalize="none"
              disabled={busy}
              aria-invalid={!!why}
              aria-describedby={`${id}-cid-d`}
              onPaste={() => setLeft(true)}
              onFocus={() => setLeft(false)}
              onBlur={() => setLeft(true)}
              onChange={(e) => change(e.target.value)}
            />
            <p id={`${id}-cid-d`} className={why ? "connect__why" : "connect__hint"} role={why ? "alert" : undefined}>
              {why ?? "The sign-in opens by itself. Then your music comes over."}
            </p>
          </li>
        </ol>
      )}
    </div>
  );
}

/**
 * The connection: how to make it, then where it stands and its settings.
 * `zip`: offer the data file as the other way, where nothing else does.
 */
export function AccountSetup({ zip = true }: { zip?: boolean }) {
  const id = useDomId();
  const a = useAccount();
  const recheck = useSettings((s) => s.settings?.streamingRecheck);
  const s = a.status;
  const root = useRef<HTMLDivElement>(null);
  if (!s || s.state === "notSetUp")
    return (
      <div ref={root} tabIndex={-1} className="import-account-setup" data-testid="account-setup">
        {/* The field goes away once it's kept: the keyboard stays here. */}
        {s ? <ConnectSteps a={a} zip={zip} onKept={() => root.current?.focus()} /> : <Skeleton width="60%" height={32} />}
      </div>
    );
  return (
    <div ref={root} tabIndex={-1} className="import-account-setup" data-testid="account-setup">
      <div className="import-source__actions">
        <AccountButtons a={a} inSettings />
        <span className="import-source__busy" role="status" data-state={s.state}>
          {accountLine(s)} {serverLine(s)}
          {s.state === "signingIn" && " If the page there says the client is invalid, that was the Client secret: choose Remove below and paste the Client ID."}
        </span>
      </div>
      <div className="setting-row" data-setting="streamingRecheck">
        <div className="setting-row__text">
          <div id={`${id}-re`} className="setting-row__title">
            Keep in step
          </div>
          <p id={`${id}-re-d`} className="setting-row__desc">
            Look for new likes, albums and playlist songs every hour.{" "}
            {s.server ? "Your server does it, also with Platter closed." : "Platter has to be open for it."} Synced.
          </p>
        </div>
        <div className="setting-row__control">
          {recheck === undefined ? (
            <Skeleton width={40} height={24} radius="pill" />
          ) : (
            <Switch
              checked={recheck}
              onChange={(v) => void updateSettings({ streamingRecheck: v })}
              labelledBy={`${id}-re`}
              describedBy={`${id}-re-d`}
            />
          )}
        </div>
      </div>
      <div className="setting-row">
        <div className="setting-row__text">
          <div className="setting-row__title">Client ID</div>
          <p className="setting-row__desc">Your developer app's. Kept in this device's keychain.</p>
        </div>
        <div className="setting-row__control">
          <Button size="sm" aria-label="Remove the Client ID" onClick={() => void a.setClientId(null)}>
            Remove
          </Button>
        </div>
      </div>
    </div>
  );
}
