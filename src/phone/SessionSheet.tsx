/**
 * Listening sessions on the phone: a slim bar over the mini player while in
 * one, and the session sheet it opens. The sheet carries everything the
 * computer spreads over its strip and dialogs: the invite as a big QR code
 * with Share and Copy, who's in it (the host can remove people), where it
 * plays for a guest (in the room, or here too), what's on and up next,
 * adding songs from the host's music, and End or Leave.
 */
import { Copy, ListPlus, Pause, Play, RefreshCw, Share2, SkipBack, SkipForward, Speaker, UserMinus, UsersRound } from "lucide-react";
import { useEffect, useState } from "react";
import { QrCode } from "../components/QrCode";
import { Switch } from "../components/Switch";
import type { ListenNow, ListenView } from "../lib/types";
import { PersonFace, canShare, expiresIn, namesLine } from "../shell/ListenStrip";
import { SessionAddSongs } from "../shell/SessionAddSongs";
import { closeInvite, controlSession, copyInvite, endSession, listenAlong, openInvite, removePerson, setRoom, shareInvite, startSession, useSocial } from "../stores/social";
import { SheetFrame, tap } from "./bits";
import { phone, usePhoneUi } from "./phoneUi";

const stoppedOf = (v: ListenView) => v.status === "hostGone" || v.status === "ended" || v.status === "removed";

/** The bar's line: who's listening, or for a guest in the room, what's on their speaker. */
export function sessionLine(v: ListenView): string {
  const host = v.hostName ?? "the host";
  if (v.status === "hostGone") return `${host} stopped answering`;
  if (v.status === "ended") return `${host} ended the session`;
  if (v.status === "removed") return `${host} removed you from the session`;
  if (v.status === "connecting") return "Joining the listening session…";
  if (v.role === "host") {
    const others = v.people.filter((p) => !p.me).map((p) => p.name);
    return others.length ? `${namesLine(others)} listening along` : "Waiting for people to join";
  }
  if (v.room && v.now?.title) return `On ${host}'s speaker: ${v.now.title}`;
  return v.room ? `On ${host}'s speaker` : `Listening along with ${host}`;
}

/**
 * Over the mini player while in a session. It also opens the sheet when a
 * session starts anywhere (a song's menu, the Where music plays sheet),
 * in place of the computer's invite dialog.
 */
export function SessionBar() {
  const v = useSocial((s) => s.listen);
  const inviteOpen = useSocial((s) => s.inviteOpen);
  useEffect(() => {
    if (!inviteOpen) return;
    closeInvite();
    if (!usePhoneUi.getState().sheets.some((s) => s.kind === "session")) phone.push({ kind: "session" });
  }, [inviteOpen]);
  if (v.role === "none") return null;
  const stopped = stoppedOf(v);
  return (
    <button
      type="button"
      className={`ph-session-bar ${stopped ? "is-stopped" : ""}`}
      aria-label={`${sessionLine(v)}. Open the listening session`}
      onClick={() => {
        tap();
        phone.push({ kind: "session" });
      }}
    >
      <span className="ph-session-bar__faces" aria-hidden="true">
        {v.people.slice(0, 3).map((p) => (
          <PersonFace key={p.id} person={p} size={20} />
        ))}
      </span>
      <span className="ph-session-bar__text">{sessionLine(v)}</span>
      {v.relay !== "ok" && !stopped && <span className="ph-session-bar__trouble">Reconnecting…</span>}
    </button>
  );
}

/** The row at the foot of Where music plays: start a session, or open the one you're in. */
export function SessionDeviceRow() {
  const v = useSocial((s) => s.listen);
  if (!listenAlong.enabled) return null;
  const inOne = v.role !== "none";
  return (
    <button
      type="button"
      className="ph-row ph-device-row"
      onClick={() => {
        tap();
        if (inOne) phone.push({ kind: "session" });
        else void startSession();
      }}
    >
      <span className="ph-device-row__icon">
        <UsersRound size={22} aria-hidden="true" />
      </span>
      <span className="ph-row__text">
        <span className="ph-row__title">{inOne ? "Listening session" : "Start a listening session"}</span>
        <span className="ph-row__sub">{inOne ? sessionLine(v) : "Friends join with a link, here or anywhere"}</span>
      </span>
    </button>
  );
}

/** Under the sheet's title: who's in it (the bar's line, except a live guest's, which names everyone). */
export function sheetLine(v: ListenView): string {
  if (v.role !== "guest" || v.status !== "live") return sessionLine(v);
  const others = v.people.filter((p) => !p.me && !p.host).map((p) => p.name);
  const host = v.hostName ?? "the host";
  return others.length ? `With ${host}, ${namesLine(others)}` : `With ${host}`;
}

/** Where the host is in the song now, from their last word and the time since. */
export function nowAt(n: ListenNow, at: number): number {
  const ms = n.playing ? n.positionMs + Math.max(0, at - n.at) : n.positionMs;
  return n.durationMs > 0 ? Math.min(ms, n.durationMs) : ms;
}

const clock = (ms: number) => {
  const s = Math.floor(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
};

/** A guest in the room: the song on the host's speaker, with controls when the host allows them. */
function OnTheirSpeaker({ v }: { v: ListenView }) {
  const n = v.now;
  const [t, setT] = useState(() => Date.now());
  useEffect(() => {
    if (!n?.playing) return;
    const id = setInterval(() => setT(Date.now()), 1000);
    return () => clearInterval(id);
  }, [n?.playing, n?.trackId]);
  const host = v.hostName ?? "the host";
  const pos = n ? nowAt(n, t) : 0;
  return (
    <div className="ph-device-card ph-session-now">
      <div className="ph-device-card__text">
        <span className="ph-device-card__route">On {host}'s speaker</span>
        <span className="ph-device-card__name">{n?.title ?? (n?.unreleased ? "An unreleased song" : "Nothing playing")}</span>
        {n?.artist && <span className="ph-session-now__artist">{n.artist}</span>}
      </div>
      <Speaker className="ph-device-card__icon" size={32} aria-hidden="true" />
      {n && n.durationMs > 0 && (
        <div className="ph-session-now__time tabular" aria-label={`${clock(pos)} of ${clock(n.durationMs)}`}>
          <span className="ph-session-now__bar">
            <span style={{ width: `${(pos / n.durationMs) * 100}%` }} />
          </span>
          <span aria-hidden="true">{clock(pos)}</span>
          <span aria-hidden="true">{clock(n.durationMs)}</span>
        </div>
      )}
      {v.guestsCanControl ? (
        <div className="ph-session-now__controls">
          <button type="button" className="ph-icon-btn" aria-label="Previous song" onClick={() => (tap(), void controlSession({ op: "previous" }))}>
            <SkipBack size={24} fill="currentColor" aria-hidden="true" />
          </button>
          <button
            type="button"
            className="ph-icon-btn ph-session-now__play"
            aria-label={n?.playing ? "Pause" : "Play"}
            onClick={() => (tap(), void controlSession({ op: n?.playing ? "pause" : "play" }))}
          >
            {n?.playing ? <Pause size={26} fill="currentColor" aria-hidden="true" /> : <Play size={26} fill="currentColor" aria-hidden="true" />}
          </button>
          <button type="button" className="ph-icon-btn" aria-label="Next song" onClick={() => (tap(), void controlSession({ op: "next" }))}>
            <SkipForward size={24} fill="currentColor" aria-hidden="true" />
          </button>
        </div>
      ) : (
        <p className="ph-session-now__note">{host} only lets others add songs.</p>
      )}
    </div>
  );
}

/** The host's invite: a QR code big enough to scan across a room, and the link to send. */
function Invite({ v }: { v: ListenView }) {
  const inv = v.invite;
  const [copied, setCopied] = useState(false);
  const [renewed, setRenewed] = useState(false);
  if (!inv)
    return (
      <div className="ph-session-invite">
        <p className="ph-rows__note">That link ran out.</p>
        <button type="button" className="ph-pill is-primary ph-pill--wide" onClick={() => void openInvite(true)}>
          <RefreshCw size={18} aria-hidden="true" />
          Make a new link
        </button>
      </div>
    );
  return (
    <div className="ph-session-invite">
      {inv.qr && <QrCode qr={inv.qr} label="QR code for the invite link" className="ph-session-invite__qr" />}
      <p className="ph-session-invite__text">
        Let people scan this, or send the link. Anyone with it can join until it runs out in {expiresIn(inv.expiresAt)}. Without Platter it opens in their
        browser.
      </p>
      <div className="ph-session-invite__actions">
        {canShare() && (
          <button type="button" className="ph-pill is-primary" onClick={() => (tap(), void shareInvite())}>
            <Share2 size={18} aria-hidden="true" />
            Share
          </button>
        )}
        <button
          type="button"
          className={`ph-pill ${canShare() ? "" : "is-primary"}`}
          onClick={() => {
            tap();
            copyInvite();
            setCopied(true);
          }}
        >
          <Copy size={18} aria-hidden="true" />
          {copied ? "Copied" : "Copy link"}
        </button>
        <button
          type="button"
          className="ph-pill"
          onClick={() => {
            tap();
            setCopied(false);
            setRenewed(true);
            void openInvite(true);
          }}
        >
          <RefreshCw size={18} aria-hidden="true" />
          New link
        </button>
      </div>
      {renewed && (
        <p className="ph-session-invite__renewed" role="status">
          New link made. The old one doesn't work any more; people already in stay in.
        </p>
      )}
    </div>
  );
}

function People({ v }: { v: ListenView }) {
  const [asking, setAsking] = useState<string | null>(null);
  return (
    <ul className="ph-rows" aria-label="People in the session">
      {v.people.map((p) => {
        const tags = [p.me && "you", p.host && "host", !p.host && p.room && "in the room", p.cantHear && "can't hear this"].filter(Boolean).join(" · ");
        return (
          <li key={p.id} className="ph-row ph-session-person">
            <PersonFace person={p} size={40} />
            <span className="ph-row__text">
              <span className="ph-row__title">{p.name}</span>
              {tags && <span className="ph-row__sub">{tags}</span>}
            </span>
            {v.role === "host" && !p.host && asking !== p.id && (
              <button type="button" className="ph-icon-btn" aria-label={`Remove ${p.name}`} onClick={() => setAsking(p.id)}>
                <UserMinus size={20} aria-hidden="true" />
              </button>
            )}
            {v.role === "host" && !p.host && asking === p.id && (
              <span className="ph-session-person__ask" role="group" aria-label={`Remove ${p.name} from the session?`}>
                <button type="button" className="ph-pill" onClick={() => setAsking(null)}>
                  Keep
                </button>
                <button
                  type="button"
                  className="ph-pill ph-row--danger"
                  onClick={() => {
                    tap("medium");
                    setAsking(null);
                    void removePerson(p.id);
                  }}
                >
                  Remove
                </button>
              </span>
            )}
          </li>
        );
      })}
    </ul>
  );
}

export function SessionSheet() {
  const v = useSocial((s) => s.listen);
  const [adding, setAdding] = useState(false);
  const none = v.role === "none";
  // The session ended from this sheet (or elsewhere): it goes.
  useEffect(() => {
    if (none) phone.pop();
  }, [none]);
  if (none) return null;
  const stopped = stoppedOf(v);
  const host = v.hostName ?? "the host";
  const live = v.status === "live";
  const title = v.role === "host" ? "Your listening session" : `${host}'s listening session`;
  const upNext = v.role === "guest" ? v.queue.filter((q) => q.title) : [];
  return (
    <SheetFrame title={title} subtitle={sheetLine(v)} onClose={phone.pop} tall>
      {stopped ? (
        <button type="button" className="ph-pill is-primary ph-pill--wide" onClick={() => void endSession()}>
          Close
        </button>
      ) : (
        <>
          {v.role === "guest" && v.room && live && <OnTheirSpeaker v={v} />}
          {v.role === "guest" && live && (
            <div className="ph-row ph-session-room">
              <span className="ph-row__text">
                <span className="ph-row__title" id="ph-session-room">
                  I'm in the room with {host}
                </span>
                <span className="ph-row__sub">{v.room ? "It plays on their speaker; nothing plays here" : "Off: it plays here too, in step with them"}</span>
              </span>
              <Switch
                checked={!!v.room}
                labelledBy="ph-session-room"
                onChange={(on) => {
                  tap("selection");
                  void setRoom(on);
                }}
              />
            </div>
          )}
          {v.role === "host" && <Invite v={v} />}
          {live && (
            <>
              <h3 className="ph-section-title">Add songs</h3>
              {adding ? (
                <SessionAddSongs autoFocus />
              ) : (
                <button type="button" className="ph-pill ph-pill--wide" onClick={() => (tap(), setAdding(true))}>
                  <ListPlus size={18} aria-hidden="true" />
                  Search {v.role === "host" ? "your" : `${host}'s`} music
                </button>
              )}
            </>
          )}
          {upNext.length > 0 && (
            <>
              <h3 className="ph-section-title">Up next</h3>
              <ol className="ph-rows" aria-label="Up next in the session">
                {upNext.slice(0, 10).map((q, i) => {
                  const who = v.people.find((p) => p.id === q.by);
                  const by = q.by === "me" || who?.me ? "you" : who?.name;
                  return (
                    <li key={`${q.trackId}-${i}`} className="ph-row ph-session-next">
                      <span className="ph-row__text">
                        <span className="ph-row__title">{q.title}</span>
                        <span className="ph-row__sub">
                          {q.artist}
                          {by ? ` · added by ${by}` : ""}
                        </span>
                      </span>
                    </li>
                  );
                })}
              </ol>
            </>
          )}
          <h3 className="ph-section-title">People ({v.people.length})</h3>
          <People v={v} />
          <button
            type="button"
            className="ph-pill ph-pill--wide ph-row--danger"
            onClick={() => {
              tap("medium");
              void endSession();
            }}
          >
            {v.role === "host" ? "End session" : "Leave"}
          </button>
        </>
      )}
    </SheetFrame>
  );
}
