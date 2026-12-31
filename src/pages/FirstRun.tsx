import { Disc3, WifiOff } from "lucide-react";
import { useState } from "react";
import { Button } from "../components/Button";
import { backend } from "../lib/backend";
import { firstRunNote, progressText, type FirstRunNote } from "../lib/firstRun";
import { useApp } from "../stores/app";
import { openSetting } from "./SoundMapPage";

/** The first-run note for this computer, or null once the library has arrived. */
export function useFirstRunNote(): FirstRunNote | null {
  const sync = useApp((s) => s.sync);
  const health = useApp((s) => s.health);
  return firstRunNote(sync, health, "computer");
}

/** Home before the library has ever arrived: music on its way, or what's in the way. */
export function FirstRun({ note }: { note: FirstRunNote }) {
  const [trying, setTrying] = useState(false);
  const Icon = note.kind === "arriving" ? Disc3 : WifiOff;
  const p = note.progress;
  return (
    <div className="empty-state first-run" role="status" data-testid="first-run" data-kind={note.kind}>
      <Icon size={40} strokeWidth={1.5} aria-hidden="true" className={note.kind === "arriving" ? "first-run__spin" : undefined} />
      <h2 className="empty-state__title">{note.title}</h2>
      <p className="empty-state__text">{note.text}</p>
      {p && (
        <div className="first-run__progress">
          <progress className="first-run__bar" max={Math.max(1, p.total)} value={p.done} aria-label={progressText(p)} />
          <p className="first-run__count">{progressText(p)}</p>
        </div>
      )}
      {note.steps.length > 0 && (
        <ol className="first-run__steps">
          {note.steps.map((s) => (
            <li key={s}>{s}</li>
          ))}
        </ol>
      )}
      {note.retry && (
        <div className="empty-state__actions">
          <Button
            variant="secondary"
            size="sm"
            disabled={trying}
            onClick={() => {
              setTrying(true);
              void (note.resync ? backend.syncNow(false) : backend.serverCheckNow())
                .catch(() => undefined)
                .finally(() => setTrying(false));
            }}
          >
            {trying ? "Trying…" : "Try again"}
          </Button>
          <Button variant="ghost" size="sm" onClick={() => openSetting("servers")}>
            Choose another server
          </Button>
        </div>
      )}
    </div>
  );
}
