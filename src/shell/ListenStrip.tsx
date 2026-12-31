import { Copy, Link, ListPlus, RefreshCw, Share2, UserMinus, UsersRound } from "lucide-react";
import { HelpButton } from "../help/HelpButton";
import { useEffect, useRef, useState } from "react";
import { Button, IconButton } from "../components/Button";
import { Dialog } from "../components/Dialog";
import { QrCode } from "../components/QrCode";
import type { ListenMissing, ListenPerson, ListenView } from "../lib/types";
import { closeInvite, copyInvite, endSession, listenAlong, openInvite, removePerson, setRoom, shareInvite, startSession, useSocial } from "../stores/social";
import { SessionAddSongs } from "./SessionAddSongs";
import { CantHearCallout, SessionInviteCard, offerText } from "./ShareMusic";
import "./social.css";

/** "Alex", "Alex and Sam", "Alex, Sam and 2 more". */
export function namesLine(names: string[]): string {
  if (names.length <= 1) return names[0] ?? "";
  if (names.length === 2) return `${names[0]} and ${names[1]}`;
  if (names.length === 3) return `${names[0]}, ${names[1]} and ${names[2]}`;
  return `${names[0]}, ${names[1]} and ${names.length - 2} more`;
}

/** Someone's face: their picture when one is shared, else their name's first letter. */
export function PersonFace({ person, size = 20 }: { person: Pick<ListenPerson, "name" | "avatar">; size?: number }) {
  const letter = [...(person.name.trim() || "?")][0].toUpperCase();
  return (
    <span className="person-face" style={{ width: size, height: size, fontSize: Math.round(size * 0.5) }} aria-hidden="true">
      {person.avatar ? <img src={person.avatar} alt="" /> : letter}
    </span>
  );
}

/** Who added a song in the session, for the queue ("Added by Alex"). */
export function addedBy(v: ListenView, trackId: string, current = false): ListenPerson | null {
  if (v.role === "none") return null;
  const id = current ? v.nowBy : v.queue.find((q) => q.trackId === trackId)?.by;
  return (id && v.people.find((p) => p.id === id)) || null;
}

/** "Not in your library: Song · Artist" (no title when the host hides it). */
export function missingText(m: ListenMissing): string {
  const what = m.title ? `${m.title}${m.artist ? ` · ${m.artist}` : ""}` : m.unreleased ? "an unreleased song" : "this song";
  return `Not in your library: ${what}`;
}

/**
 * The note on the session's song: for a guest, that it isn't in their
 * library or that a copy of another length plays; for the host, who can't
 * hear it. Null when there's nothing to say.
 */
export function listenNote(v: ListenView): string | null {
  if (v.status !== "live") return null;
  if (v.role === "guest") return v.missing ? missingText(v.missing) : v.anotherVersion ? "Another version" : null;
  if (v.role === "host" && v.cantHear.length > 0) return `${namesLine(v.cantHear)} can't hear this`;
  return null;
}

/** The note under the song in the player bar (quiet text, never a toast). */
export function ListenMark() {
  const note = useSocial((s) => listenNote(s.listen));
  if (!note) return null;
  return (
    <div className="listen-mark truncate" role="status">
      {note}
    </div>
  );
}

function stripText(v: ListenView): string {
  const host = v.hostName ?? "the host";
  if (v.role === "host") {
    const others = v.people.filter((p) => !p.me).map((p) => p.name);
    return others.length ? `Listening session: ${namesLine(others)} listening along` : "Listening session: waiting for people to join";
  }
  if (v.status === "hostGone") return `${host} stopped answering`;
  if (v.status === "ended") return `${host} ended the listening session`;
  if (v.status === "removed") return `${host} removed you from the listening session`;
  if (v.status === "connecting") return v.hostName ? `Joining ${host}'s listening session…` : "Joining the listening session…";
  const others = v.people.filter((p) => !p.me && !p.host).map((p) => p.name);
  const base = others.length ? `Listening along with ${host}, ${namesLine(others)}` : `Listening along with ${host}`;
  if (!v.room) return base;
  const song = v.now?.title ? `: ${v.now.title}${v.now.artist ? ` · ${v.now.artist}` : ""}` : "";
  return `${base} · on ${host}'s speaker${song}`;
}

/** The guest's line on where it plays: in the room (their speaker) or here too. */
export function roomLabel(room: boolean): string {
  return room ? "Play here too" : "I'm in the room";
}

const RELAY_TEXT: Partial<Record<ListenView["relay"], string>> = {
  unreachable: "Can't reach the relay. Trying again…",
  limited: "The relay is busy. Trying again in a while…",
};

/** The strip above the player bar while in a listening session: who's in it, inviting, and how to leave. */
export function ListenStrip() {
  const v = useSocial((s) => s.listen);
  const [peopleOpen, setPeopleOpen] = useState(false);
  const [addOpen, setAddOpen] = useState(false);
  const people = useRef<HTMLDivElement>(null);
  // A new session (or none) starts with the list closed.
  useEffect(() => setPeopleOpen(false), [v.sessionId, v.status]);
  useEffect(() => {
    if (!peopleOpen) return;
    const away = (e: MouseEvent) => {
      if (!people.current?.contains(e.target as Node)) setPeopleOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [peopleOpen]);
  if (v.role === "none") return <InviteDialog />;
  const stopped = v.status === "hostGone" || v.status === "ended" || v.status === "removed";
  const relay = !stopped ? RELAY_TEXT[v.relay] : undefined;
  const note = listenNote(v);
  return (
    <div className={`listen-strip ${stopped ? "listen-strip--stopped" : ""}`} role="region" aria-label="Listening session">
      {!stopped && <CantHearCallout v={v} />}
      {!stopped && <SessionInviteCard />}
      <UsersRound size={14} aria-hidden="true" />
      <span className="listen-strip__faces" aria-hidden="true">
        {v.people.slice(0, 5).map((p) => (
          <PersonFace key={p.id} person={p} size={20} />
        ))}
      </span>
      <span className="listen-strip__text truncate" role="status">
        {stripText(v)}
        {relay && <span className="listen-strip__relay"> · {relay}</span>}
        {note && (
          <span className="listen-strip__note">
            {" · "}
            {note}
            {v.missing && ". Waiting for the next song."}
          </span>
        )}
      </span>
      {/* Later, next to a missing song: "Add to Missing list", and "Request" through this person's own Lidarr when they set one up. */}
      {!stopped && v.people.length > 0 && (
        <div className="listen-people" ref={people}>
          <button type="button" className="listen-strip__btn" aria-expanded={peopleOpen} onClick={() => setPeopleOpen((o) => !o)}>
            People ({v.people.length})
          </button>
          {peopleOpen && <PeopleList v={v} />}
        </div>
      )}
      {!stopped && v.status === "live" && (
        <button type="button" className="listen-strip__btn" onClick={() => setAddOpen(true)}>
          <ListPlus size={14} aria-hidden="true" />
          Add songs
        </button>
      )}
      {v.role === "guest" && v.status === "live" && (
        <button type="button" className="listen-strip__btn" aria-pressed={!!v.room} title={v.room ? "It plays on the host's speaker; play it here too" : "It plays on the host's speaker; nothing plays here"} onClick={() => void setRoom(!v.room)}>
          {roomLabel(!!v.room)}
        </button>
      )}
      {v.role === "host" && (
        <button type="button" className="listen-strip__btn" onClick={() => void openInvite()}>
          <Link size={14} aria-hidden="true" />
          Invite
        </button>
      )}
      <button type="button" className="listen-strip__btn" onClick={() => void endSession()}>
        {v.role === "host" ? "End session" : stopped ? "Close" : "Leave"}
      </button>
      <InviteDialog />
      <Dialog open={addOpen} onClose={() => setAddOpen(false)} label="Add songs to the session" className="confirm session-add-dialog">
        <h2 className="confirm__title">Add songs to the session</h2>
        <SessionAddSongs autoFocus />
        <div className="confirm__actions">
          <Button variant="ghost" onClick={() => setAddOpen(false)}>
            Done
          </Button>
        </div>
      </Dialog>
    </div>
  );
}

/** Everyone in the session; the host can remove guests. */
function PeopleList({ v }: { v: ListenView }) {
  // Removing someone asks once, right in the row.
  const [asking, setAsking] = useState<string | null>(null);
  return (
    <ul className="listen-people__list" aria-label="People in the session">
      {v.people.map((p) => (
        <li key={p.id} className="listen-people__row">
          <PersonFace person={p} size={28} />
          <span className="listen-people__name truncate">
            {p.name}
            {p.me && <span className="listen-people__tag"> (you)</span>}
            {p.host && <span className="listen-people__tag"> · host</span>}
            {p.cantHear && <span className="listen-people__tag listen-people__tag--cant"> · can't hear this</span>}
            {!p.host && p.room && <span className="listen-people__tag"> · in the room</span>}
            {v.role === "host" && p.offer && <span className="listen-people__offer">{offerText(p)}</span>}
          </span>
          {v.role === "host" && !p.host && asking !== p.id && (
            <IconButton size="sm" label={`Remove ${p.name}`} icon={<UserMinus size={16} />} onClick={() => setAsking(p.id)} />
          )}
          {v.role === "host" && !p.host && asking === p.id && (
            <span className="listen-people__confirm" role="group" aria-label={`Remove ${p.name} from the session?`}>
              <button
                type="button"
                className="listen-strip__btn"
                autoFocus
                onClick={() => {
                  setAsking(null);
                  void removePerson(p.id);
                }}
              >
                Remove
              </button>
              <button type="button" className="listen-strip__btn" onClick={() => setAsking(null)}>
                Keep
              </button>
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}

/** The system share sheet is there (phones, some browsers). */
export function canShare(): boolean {
  return typeof navigator !== "undefined" && typeof (navigator as Navigator & { share?: unknown }).share === "function";
}

export function expiresIn(at: number): string {
  const h = Math.max(0, Math.round((at - Date.now()) / 3_600_000));
  if (h >= 48) return `${Math.round(h / 24)} days`;
  if (h >= 1) return h === 1 ? "1 hour" : `${h} hours`;
  return "less than an hour";
}

/** The invite: one link and its QR code for everyone, until it runs out or a new one replaces it. */
export function InviteDialog() {
  const open = useSocial((s) => s.inviteOpen);
  const inv = useSocial((s) => s.listen.invite);
  const [copied, setCopied] = useState(false);
  const [renewed, setRenewed] = useState(false);
  const copyBtn = useRef<HTMLButtonElement>(null);
  const firstLink = useRef<string | undefined>(undefined);
  useEffect(() => {
    setCopied(false);
    // A new link reads the same at its start, so say a new one was made.
    if (!open) {
      firstLink.current = undefined;
      setRenewed(false);
    } else if (firstLink.current === undefined) {
      firstLink.current = inv?.link;
    } else if (inv?.link && inv.link !== firstLink.current) {
      setRenewed(true);
    }
  }, [inv?.link, open]);
  return (
    <Dialog open={open} onClose={closeInvite} label="Invite people to listen along" className="confirm invite-dialog" initialFocus={copyBtn}>
      <div className="help-heading">
        <h2 className="confirm__title">Invite people to listen along</h2>
        <HelpButton page="listening-together" anchor="invite-links-and-qr-codes" label="How invites work" inline />
      </div>
      {inv ? (
        <>
          <p className="confirm__body">
            Send this link, or let people scan the code. Anyone with it can join until it runs out in {expiresIn(inv.expiresAt)}. Without Platter it
            opens in their phone's browser: they join from the room, see what's on and add songs. With Platter they can listen from anywhere. They
            only ever see your name.
          </p>
          <div className="invite-dialog__code">
            {inv.qr && <QrCode qr={inv.qr} label="QR code for the invite link" className="invite-dialog__qr" />}
            <div className="invite-dialog__link">
              <input className="setting-text" readOnly value={inv.link} aria-label="Invite link" onFocus={(e) => e.currentTarget.select()} />
              <Button
                ref={copyBtn}
                size="sm"
                variant="primary"
                icon={<Copy size={14} />}
                onClick={() => {
                  copyInvite();
                  setCopied(true);
                }}
              >
                {copied ? "Copied" : "Copy link"}
              </Button>
              {canShare() && (
                <Button size="sm" variant="secondary" icon={<Share2 size={14} />} onClick={() => void shareInvite()}>
                  Share
                </Button>
              )}
            </div>
          </div>
          {renewed && (
            <p className="invite-dialog__renewed" role="status">
              New link made. The old one doesn't work any more; people already in stay in.
            </p>
          )}
        </>
      ) : (
        <p className="confirm__body" role="status">
          That link ran out. Make a new one.
        </p>
      )}
      <div className="confirm__actions">
        <Button variant="secondary" icon={<RefreshCw size={14} />} onClick={() => void openInvite(true)}>
          New link
        </Button>
        <Button variant="ghost" onClick={closeInvite}>
          Done
        </Button>
      </div>
    </Dialog>
  );
}

/**
 * "Listen along" at the foot of the device picker: one quiet row that
 * starts a listening session on what's playing. Hidden while in one.
 */
export function SessionCard() {
  const role = useSocial((s) => s.listen.role);
  if (!listenAlong.enabled || role !== "none") return null;
  return (
    <div className="session-row" role="group" aria-label="Listen along">
      <button type="button" className="output-row" aria-label="Start a listening session" onClick={() => void startSession()}>
        <span className="output-row__icon" aria-hidden="true">
          <UsersRound size={20} />
        </span>
        <span className="output-row__text">
          <span className="output-row__name truncate">Listen along</span>
          <span className="output-row__sub truncate">Start a session so friends can listen with you</span>
        </span>
      </button>
    </div>
  );
}
