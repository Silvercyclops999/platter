/**
 * One-click Get for an album the library doesn't have. A click sends it
 * straight into the request path (every check runs in the core) after a
 * few seconds in which it can be undone; the button then follows the
 * request as Lidarr works on it. The request dialog opens only for the very
 * first request (its name is typed once), when a check says no (with why),
 * or every time when "Ask before each Get" is on. Someone the server is
 * shared with sees Request instead (RequestButton.tsx).
 */
import { Check, CircleAlert, Clock, Download, LoaderCircle, RotateCw, Search } from "lucide-react";
import { Suspense, lazy, useEffect, useRef, useState } from "react";
import { AnotherCopy } from "../components/AnotherCopy";
import { Button } from "../components/Button";
import { backend } from "../lib/backend";
import type { AppError, LidarrGetOutcome, LidarrRequest, LidarrRequestInput, LidarrRequestState } from "../lib/types";
import { nav } from "../stores/router";
import { useIsGuest } from "../stores/asks";
import { upsertRequest, useRequestFor } from "../stores/requests";
import { useSettings } from "../stores/settings";
import { toast } from "../stores/toasts";
import { RequestButton } from "./RequestButton";
import "./lidarr-request.css";

const LidarrRequestDialog = lazy(() => import("./LidarrRequest").then((m) => ({ default: m.LidarrRequestDialog })));

/** How long a Get can be undone before it's sent. */
export const GET_UNDO_MS = 3000;

const errText = (e: unknown) => (e && typeof e === "object" && "message" in e ? String((e as AppError).message) : "");

/** What a Get button says for a request state. */
export function getLabel(state: LidarrRequestState, progress?: number | null): string {
  switch (state) {
    case "queued":
      return "Waiting to send";
    case "requested":
      return "Requested";
    case "searching":
      return "Looking for a copy";
    case "downloading":
      return progress != null ? `Downloading ${progress}%` : "Downloading";
    case "importing":
      return "Importing";
    case "imported":
      return "In your library";
    case "failed":
      return "Didn't come through";
    case "notFound":
      return "Not found yet";
  }
}

/** Why a request that isn't moving waits, when it's something time fixes. */
function waitLabel(rec: LidarrRequest | null, short: boolean): string | null {
  if (rec?.state === "searching" && rec.comesOut) return short ? "Not out" : "Not out yet";
  if (rec?.state === "importing" && rec.blocked) return short ? "Waiting" : "Needs a look";
  if (rec?.state === "queued" && rec.waitUntil) return short ? "Waiting" : "Not listed yet";
  return null;
}

/** What a request that waits here says when there's nothing more to tell. */
const QUEUED_NOTE = "Sends when Platter can reach Lidarr.";

/** The short label a card's narrow pill uses (the full one is its tooltip). */
export function getShortLabel(state: LidarrRequestState, progress?: number | null): string {
  switch (state) {
    case "queued":
      return "Waiting";
    case "searching":
      return "Searching";
    case "downloading":
      return progress != null ? `${progress}%` : "Downloading";
    case "notFound":
      return "Not found";
    case "failed":
      return "Failed";
    default:
      return getLabel(state, progress);
  }
}

export interface GetTarget {
  releaseGroupId: string;
  title: string;
  artist: string;
  artistMbid?: string | null;
  artistId?: string | null;
  /** Cover art (kept with a request on this device). */
  thumb?: string | null;
}

type GetButtonProps = {
  album: GetTarget;
  /** The request state the list came with (the live one wins). */
  known?: LidarrRequestState | null;
  libraryAlbumId?: string | null;
  /** Why it can't be asked for, when that's known already. */
  refusal?: string | null;
  lidarrReady: boolean;
  size?: "sm" | "md";
  onChanged?: () => void;
  /** What the button says before it's clicked ("Get the album" on a song). */
  idleLabel?: string;
  /** On a card: short state labels that fit its width, the full one as a tooltip. */
  compact?: boolean;
};

/**
 * Get for the server's owner; Request (asks the owner) for someone the
 * server is shared with.
 */
export function GetButton(props: GetButtonProps) {
  const guest = useIsGuest();
  if (guest) return <RequestButton album={props.album} libraryAlbumId={props.libraryAlbumId} size={props.size} idleLabel={props.idleLabel} compact={props.compact} />;
  return <OwnerGetButton {...props} />;
}

function OwnerGetButton({ album, known = null, libraryAlbumId = null, refusal = null, lidarrReady, size = "sm", onChanged, idleLabel = "Get", compact = false }: GetButtonProps) {
  const rec = useRequestFor(album.releaseGroupId);
  const askFirst = useSettings((s) => s.settings?.askBeforeGet === true);
  const [phase, setPhase] = useState<"idle" | "undo" | "checking">("idle");
  const [needs, setNeeds] = useState<LidarrGetOutcome["needs"]>(null);
  const [dialog, setDialog] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mounted = useRef(true);
  const sendNow = useRef<() => Promise<void>>(async () => {});
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // Gone while the Get could still be undone (the row scrolled away or
      // was opened): it's sent now rather than lost.
      if (timer.current) {
        clearTimeout(timer.current);
        void sendNow.current();
      }
    };
  }, []);
  const input: LidarrRequestInput = {
    releaseGroupId: album.releaseGroupId,
    title: album.title,
    artist: album.artist,
    artistId: album.artistId ?? null,
    artistMbid: album.artistMbid ?? null,
  };
  const state = rec?.state ?? known ?? null;
  const name = album.title;

  const send = async () => {
    timer.current = null;
    setPhase("checking");
    try {
      const out = await backend.lidarrGet(input);
      if (out.record) {
        upsertRequest(out.record);
        setNeeds(null);
        onChanged?.();
      } else if (out.needs && !mounted.current) {
        // The button is gone, so say it where it can still be seen.
        toast.info(out.needs.kind === "firstTime" ? `${name} wasn't sent: your first request is confirmed by typing its name. Get it again` : `${name} needs you: ${out.needs.reason}`);
      } else if (out.needs) {
        setNeeds(out.needs);
        // The first request ever goes through the dialog (its name is typed once).
        if (out.needs.kind === "firstTime") setDialog(true);
      }
    } catch (e) {
      toast.error(errText(e) || `Couldn't get ${name}. Try again in a moment`);
    } finally {
      setPhase("idle");
    }
  };
  sendNow.current = send;

  const get = () => {
    if (askFirst) {
      setDialog(true);
      return;
    }
    setNeeds(null);
    setPhase("undo");
    timer.current = setTimeout(() => void send(), GET_UNDO_MS);
  };

  const undo = () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
    setPhase("idle");
  };

  const searchAgain = async () => {
    if (!rec) return;
    try {
      upsertRequest(await backend.lidarrSearchAgain(rec.id));
    } catch (e) {
      toast.error(errText(e) || "Lidarr didn't take the search. Try again later");
    }
  };

  const dialogEl = dialog ? (
    <Suspense fallback={null}>
      <LidarrRequestDialog
        open
        input={input}
        onClose={() => setDialog(false)}
        onDone={(r) => {
          setDialog(false);
          setNeeds(null);
          upsertRequest(r);
          onChanged?.();
        }}
      />
    </Suspense>
  ) : null;

  if (libraryAlbumId || state === "imported") {
    return (
      <span className="lidarr-state lidarr-state--imported get-state">
        <Check size={14} aria-hidden="true" />
        In your library
      </span>
    );
  }
  if (phase !== "idle") {
    return (
      <span className="get-row">
        <span className="lidarr-state lidarr-state--checking get-state" role="status">
          <LoaderCircle size={14} aria-hidden="true" className="get-spin" />
          Checking
        </span>
        {phase === "undo" && (
          <Button size="sm" variant="ghost" onClick={undo} aria-label={`Undo Get ${name}`}>
            Undo
          </Button>
        )}
      </span>
    );
  }
  const why = needs?.kind === "refused" ? needs.reason : !state || state === "failed" ? refusal : null;
  if (why) {
    return (
      <>
        <Button size={size} variant="secondary" icon={<CircleAlert size={14} />} title={why} onClick={() => setDialog(true)} aria-label={`${name} needs you: ${why}`}>
          Needs you
        </Button>
        {dialogEl}
      </>
    );
  }
  if (state && state !== "failed") {
    const full = waitLabel(rec, false) ?? getLabel(state, rec?.progress);
    const Icon = state === "queued" || waitLabel(rec, false) ? Clock : state === "notFound" ? Search : Download;
    return (
      <span className="get-row">
        <span
          className={`lidarr-state lidarr-state--${state} get-state ${compact ? "get-state--compact" : ""}`}
          role="status"
          title={compact ? [full, rec?.message].filter(Boolean).join(". ") : (rec?.message ?? undefined)}
          aria-label={compact ? full : undefined}
        >
          <Icon size={14} aria-hidden="true" />
          <span className="get-state__text">{compact ? (waitLabel(rec, true) ?? getShortLabel(state, rec?.progress)) : full}</span>
        </span>
        {!compact && rec?.message && rec.message !== QUEUED_NOTE && <span className="get-note">{rec.message}</span>}
        {!compact && state === "importing" && rec?.blocked && <AnotherCopy requestId={rec.id} downloadId={rec.blocked} title={name} />}
        {state === "notFound" && rec && (
          <>
            <Button size="sm" variant="secondary" icon={<RotateCw size={14} />} onClick={() => void searchAgain()} aria-label={`Search again for ${name}`}>
              Search again
            </Button>
            <Button size="sm" variant="ghost" onClick={() => nav.go({ name: "search", query: `${album.artist} ${album.title}` })} aria-label={`Try another edition of ${name}`}>
              Try another edition
            </Button>
          </>
        )}
      </span>
    );
  }
  if (!lidarrReady) return null;
  return (
    <>
      <Button
        size={size}
        variant={state === "failed" ? "secondary" : "primary"}
        icon={<Download size={14} />}
        onClick={get}
        aria-label={`${state === "failed" ? "Get again" : idleLabel === "Get" ? "Get" : `${idleLabel},`} ${name}`}
        title={state === "failed" ? (rec?.message ?? undefined) : undefined}
      >
        {state === "failed" ? "Get again" : idleLabel}
      </Button>
      {state === "failed" && !compact && rec?.message && <span className="get-note">{rec.message}</span>}
      {dialogEl}
    </>
  );
}
