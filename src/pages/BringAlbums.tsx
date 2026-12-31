/**
 * The albums to get, in three lists. First the ones saved whole or wanted
 * for two or more songs, which the page's main button gets. Then the ones
 * wanted for a single song, folded away with their own button, since an
 * album for one song is a lot of downloading. Last the ones by artists left
 * out: a protected artist's can be asked for one at a time, a blocked one's
 * can't.
 */
import { ChevronDown, Heart, RotateCw } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Art } from "../components/Art";
import { Button } from "../components/Button";
import type { BringAlbum, BringStatus } from "../lib/importTypes";
import { useDomId } from "../lib/domId";
import { useSettings } from "../stores/settings";

const n = (v: number) => v.toLocaleString();
const plural = (v: number, one: string, many = `${one}s`) => `${n(v)} ${v === 1 ? one : many}`;

/** Rows shown before "Show more", and how many more each press adds. */
const PAGE = 50;

/** "About 30 a day, so around 8 days." */
export function paceLine(albums: number, perDay: number): string {
  const days = Math.ceil(albums / Math.max(1, perDay));
  if (days <= 1) return "They can all be asked for today.";
  const long = days > 21 ? `${n(Math.round(days / 7))} weeks` : `${n(days)} days`;
  return `About ${n(perDay)} a day, so around ${long}.`;
}

/** The pace for this many albums, from the user's albums-a-day setting. */
export function Pace({ albums }: { albums: number }) {
  const perDay = useSettings((s) => s.settings?.bringInPerDay);
  return perDay ? <>{paceLine(albums, perDay)}</> : null;
}

const STATE_WORDS: Record<BringAlbum["state"], string> = {
  missing: "Not asked for yet",
  picking: "Finding it",
  asked: "On the way",
  notFound: "Lidarr couldn't find it",
  here: "Here",
};

function AlbumRow({ a, i, onGet }: { a: BringAlbum; i: number; onGet: (key: string) => void }) {
  const blocked = a.group === "blocked" && (a.state === "missing" || a.state === "notFound");
  // Left out with a reason: the library has it already.
  const have = a.state === "missing" && a.group === "protected" && !!a.reason;
  const word = blocked ? "Blocked in Lidarr" : have ? "Already here" : a.state === "missing" && a.group === "protected" ? "Protected" : STATE_WORDS[a.state];
  return (
    <li className={`bring-row bring-album is-${a.state}`} aria-label={`${a.album} by ${a.artist}, ${word}`}>
      <span className="bring-row__num tabular" aria-hidden="true">
        {i + 1}
      </span>
      <Art path={a.thumb} size={40} kind="album" monogram={a.album} className="bring-row__art" />
      <span className="bring-row__text">
        <span className="bring-row__title truncate">{a.album}</span>
        <span className="bring-row__sub truncate">{a.artist}</span>
      </span>
      <span className="bring-album__liked tabular">
        {a.liked > 0 ? (
          <>
            <Heart size={12} aria-hidden="true" fill="currentColor" /> {plural(a.liked, "liked song")}
          </>
        ) : a.songs > 0 ? (
          plural(a.songs, "song")
        ) : (
          "Saved album"
        )}
      </span>
      <span className="bring-album__state">
        {/* The list says it for the ones just waiting. */}
        {(a.state !== "missing" || a.group === "protected" || a.group === "blocked") && <span className="bring-album__word">{word}</span>}
        {a.state === "notFound" && !blocked && a.reason && <span className="bring-album__reason">{a.reason.replace(/^Lidarr couldn't find it\.\s*/, "")}</span>}
        {have && <span className="bring-album__reason">{a.reason}</span>}
      </span>
      {a.state === "notFound" && !blocked ? (
        <Button size="sm" variant="ghost" icon={<RotateCw size={14} />} onClick={() => onGet(a.key)}>
          Try again
        </Button>
      ) : a.state === "missing" && a.group === "protected" && !have ? (
        <Button size="sm" variant="ghost" aria-label={`Get ${a.album}`} onClick={() => onGet(a.key)}>
          Get
        </Button>
      ) : (
        <span className="bring-album__end" />
      )}
    </li>
  );
}

/** The rows, a page at a time. */
function Rows({ list, label, onGet }: { list: BringAlbum[]; label: string; onGet: (key: string) => void }) {
  const [shown, setShown] = useState(PAGE);
  const rest = list.length - shown;
  return (
    <>
      <ul className="bring-rows bring-rows--albums" aria-label={label}>
        {list.slice(0, shown).map((a, i) => (
          <AlbumRow key={a.key} a={a} i={i} onGet={onGet} />
        ))}
      </ul>
      {rest > 0 && (
        <Button size="sm" variant="ghost" className="bring-more" onClick={() => setShown((v) => v + PAGE)}>
          Show {n(Math.min(PAGE, rest))} more of {n(rest)}
        </Button>
      )}
    </>
  );
}

/** A list folded behind its heading. */
function Folded({ title, count, lead, action, children }: { title: string; count: number; lead: ReactNode; action?: ReactNode; children: ReactNode }) {
  const id = useDomId();
  const [open, setOpen] = useState(false);
  return (
    <section className="detail-section bring-section" aria-labelledby={`${id}-h`}>
      <h2 id={`${id}-h`} className="shelf__title bring-section__title">
        <button type="button" className="bring-fold" aria-expanded={open} aria-controls={`${id}-l`} onClick={() => setOpen((v) => !v)}>
          {title}
          <span className="bring-fold__count tabular">{n(count)}</span>
          <ChevronDown size={18} aria-hidden="true" className="bring-fold__icon" />
        </button>
      </h2>
      <p className="bring-text bring-text--muted">{lead}</p>
      {action && <div className="bring-fold__action">{action}</div>}
      <div id={`${id}-l`} hidden={!open}>
        {open && children}
      </div>
    </section>
  );
}

export interface AlbumsProps {
  st: BringStatus;
  asking: boolean;
  onGet: (key: string) => void;
  onGetSingles: () => void;
}

export function BringAlbums({ st, asking, onGet, onGetSingles }: AlbumsProps) {
  const p = st.progress;
  // Once asked for, an album is on the first list whatever it's wanted for.
  const main = st.albums.filter((a) => a.group === "main" || a.state !== "missing");
  const singles = st.albums.filter((a) => a.group === "single" && a.state === "missing");
  const out = st.albums.filter((a) => (a.group === "protected" || a.group === "blocked") && a.state === "missing");
  const blocked = out.filter((a) => a.group === "blocked").length;
  return (
    <>
      {main.length > 0 && (
        <section className="detail-section bring-section" aria-labelledby="bring-albums">
          <h2 id="bring-albums" className="shelf__title bring-section__title">
            Albums to get
          </h2>
          {p.onTheWay > 0 ? (
            <p className="bring-text bring-text--muted">
              <span className="bring-progress" role="status" data-testid="bring-progress">
                {plural(p.onTheWay, "album")} on the way, {n(p.here)} here so far.
              </span>{" "}
              A few come each day so Lidarr isn't flooded, most loved first. Their liked songs are liked and slotted into your playlists as they arrive.
            </p>
          ) : (
            <p className="bring-text bring-text--muted">
              Albums you saved and ones with two or more songs you want, most loved first. Their songs are liked and added to your playlists as they arrive.
            </p>
          )}
          {st.lidarr.practiceUntil && (
            <p className="bring-text bring-text--muted">
              Lidarr is in its practice week until {new Date(st.lidarr.practiceUntil * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric" })}: Platter lists what it would get, then starts getting it.
            </p>
          )}
          <Rows list={main} label="Albums to get" onGet={onGet} />
        </section>
      )}
      {singles.length > 0 && (
        <Folded
          title="For one song each"
          count={singles.length}
          lead={
            <>
              Each of these is a whole album for a single song, so the main Get leaves them out.{!st.lidarr.practiceUntil && <> <Pace albums={singles.length} /></>}
            </>
          }
          action={
            <Button size="sm" variant="secondary" disabled={asking} onClick={onGetSingles}>
              Get {singles.length === 1 ? "this one" : `these ${n(singles.length)}`}
            </Button>
          }
        >
          <Rows list={singles} label="Albums for one song each" onGet={onGet} />
        </Folded>
      )}
      {out.length > 0 && (
        <Folded
          title="Left out"
          count={out.length}
          lead={
            blocked === out.length
              ? "By artists blocked in Lidarr, so Platter doesn't ask for them."
              : blocked > 0
                ? "By protected artists and ones blocked in Lidarr. A protected artist's album comes only when you get it yourself."
                : "By protected artists. Their albums come only when you get them yourself, and ones you have are never downloaded again."
          }
        >
          <Rows list={out} label="Albums left out" onGet={onGet} />
        </Folded>
      )}
    </>
  );
}
