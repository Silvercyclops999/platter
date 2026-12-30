/**
 * What came over and what's still missing, one line for each kind of music:
 * liked songs, playlists, saved albums, artists followed and the listening
 * history. A kind nothing was brought for isn't listed, except the two that
 * can still come: the artists from the connected account and the history
 * from the data file.
 */
import type { ReactNode } from "react";
import { backend } from "../lib/backend";
import { failText } from "../lib/errorText";
import { BRING_CHOICES } from "../lib/importStrings";
import type { AccountStatus, BringStatus } from "../lib/importTypes";
import { nav } from "../stores/router";
import { toast } from "../stores/toasts";
import { ACCOUNT_SOURCE, useAccount } from "./AccountConnect";

const n = (v: number) => v.toLocaleString();

interface Line {
  label: string;
  /** Here, out of all; no bar without it. */
  of?: { found: number; total: number };
  value: string;
  note?: ReactNode;
}

const openSetup = () => nav.go({ name: "settings", page: "libraryImport" });

/** "Paper Lanterns, The Quiet Hours and 3 more". */
function named(names: string[]): string {
  const shown = names.slice(0, 4);
  const rest = names.length - shown.length;
  if (rest > 0) return `${shown.join(", ")} and ${n(rest)} more`;
  return shown.length > 1 ? `${shown.slice(0, -1).join(", ")} and ${shown[shown.length - 1]}` : shown.join("");
}

function artists(s: AccountStatus | null): Line | null {
  if (!s) return null;
  if (s.state === "reading" && !s.lastRead) return { label: "Artists you follow", value: "Reading now" };
  if (s.moreAccess || !s.lastRead)
    return {
      label: "Artists you follow",
      value: "Not yet",
      note: (
        <>
          {s.moreAccess ? "They come once you sign in again. " : "They come from your connected account. "}
          <button type="button" className="bring-link" onClick={openSetup}>
            {s.moreAccess ? "Sign in" : "Connect it"}
          </button>
        </>
      ),
    };
  const total = s.followed + s.unmatched.length;
  if (!total) return null;
  return {
    label: "Artists you follow",
    of: { found: s.followed, total },
    value: `${n(s.followed)} of ${n(total)}`,
    note: s.unmatched.length ? `Couldn't be sure who ${named(s.unmatched)} ${s.unmatched.length === 1 ? "is" : "are"}. Follow them from their pages.` : undefined,
  };
}

function history(st: BringStatus): Line {
  const { plays, playsSince } = st.summary;
  if (plays > 0)
    return {
      label: "Listening history",
      value: `${n(plays)} ${plays === 1 ? "play" : "plays"}`,
      note: playsSince ? `Since ${new Date(playsSince).toLocaleDateString(undefined, { month: "long", year: "numeric" })}` : undefined,
    };
  const link = BRING_CHOICES.find((c) => c.id === "streaming")?.link;
  return {
    label: "Listening history",
    value: "Not yet",
    note: (
      <>
        It only comes in the data file.{" "}
        {link && (
          <button type="button" className="bring-link" onClick={() => void backend.importOpenLink(link.url).catch((e) => toast.error(failText("Couldn't open the page", e)))}>
            {link.label}
          </button>
        )}
      </>
    ),
  };
}

export function BringOverview({ st }: { st: BringStatus }) {
  const s = st.summary;
  const account = useAccount().status;
  // Only that service has these two; a library file or a list never will.
  const service = s.sources.some((x) => x === "streaming" || x === ACCOUNT_SOURCE);
  const counted = (label: string, of: { found: number; total: number }): Line | null =>
    of.total ? { label, of, value: `${n(of.found)} of ${n(of.total)}` } : null;
  const lines = [
    counted("Liked songs", s.liked),
    counted(`Songs in ${s.playlists === 1 ? "your playlist" : `${n(s.playlists)} playlists`}`, s.listed),
    counted("Saved albums", s.saved),
    service ? artists(account) : null,
    service || s.plays > 0 ? history(st) : null,
  ].filter((l): l is Line => !!l);
  if (!lines.length) return null;
  return (
    <section className="detail-section bring-section" aria-labelledby="bring-overview">
      <h2 id="bring-overview" className="shelf__title bring-section__title">
        In your library
      </h2>
      <ul className="bring-kinds" aria-label="What's in your library">
        {lines.map((l) => (
          <li key={l.label} className="bring-kind">
            <span className="bring-kind__label">{l.label}</span>
            <span className="bring-kind__value tabular">{l.value}</span>
            {l.of && (
              <span className="bring-kind__bar" aria-hidden="true">
                <span style={{ transform: `scaleX(${l.of.found / l.of.total})` }} />
              </span>
            )}
            {l.note && <span className="bring-kind__note">{l.note}</span>}
          </li>
        ))}
      </ul>
      {s.missingSongs > 0 && (
        <p className="bring-text bring-text--muted bring-kinds__more">
          <button type="button" className="bring-link" onClick={() => nav.go({ name: "import", view: "missing" })}>
            See the songs that aren't here
          </button>
        </p>
      )}
    </section>
  );
}
