/**
 * "New to you": songs to try (another list every day, a tap gets one and
 * plays it) and artists like the ones you play most that aren't in your
 * library (ListenBrainz similar artists and MusicBrainz relationships). The
 * artists are a Home shelf too. "Not interested" hides an artist for good (undo
 * from the toast or in Settings).
 */
import { useEffect, useState } from "react";
import { Shelf, ShelfItem } from "../components/Shelf";
import { Button } from "../components/Button";
import { CardSkeleton } from "../components/Card";
import { backend } from "../lib/backend";
import type { CatArtist, NewArtist, NewToYou, TrySong } from "../lib/types";
import { nav } from "../stores/router";
import { loadSettings, useSettings } from "../stores/settings";
import { toast } from "../stores/toasts";
import { CatalogueArtistCard, useDismissed, useOnline } from "./catalogue";
import { useGetSpots } from "./lidarrShared";
import { CatalogueRow, CatalogueSkeleton, songRow, useTapPlays } from "./SearchCatalogue";
import "./search.css";
import "./catalogue.css";

/** Most cards on the Home shelf. */
const SHELF_MAX = 12;

const asArtist = (a: NewArtist): CatArtist => ({ mbid: a.mbid, name: a.name, disambiguation: null, kind: null, photo: null, libraryId: null });

/** The list, with "Not interested" applied at once. Nothing while the setting is off or offline. */
export function useNewToYou(): NewToYou | null {
  const on = useSettings((s) => s.settings?.homeNewToYou !== false);
  const online = useOnline();
  const dismissed = useDismissed();
  const [data, setData] = useState<NewToYou | null>(null);
  useEffect(() => {
    if (!on || !online) {
      setData(null);
      return;
    }
    let alive = true;
    backend.newToYou().then(
      (d) => alive && setData(d),
      () => alive && setData(null),
    );
    return () => {
      alive = false;
    };
  }, [on, online]);
  if (!data) return null;
  const gone = new Set(dismissed.map((d) => d.mbid));
  return { ...data, artists: data.artists.filter((a) => !gone.has(a.mbid)) };
}

/** What the page says while it's off, with what turning it on sends. */
export const NEW_TO_YOU_ASK = "Songs and artists like the ones you play most, that you don't have yet. To find them, Platter asks ListenBrainz and MusicBrainz about those artists. Nothing else about you is sent.";

/** Saved before the page looks, so the first look already counts as on. */
export async function turnOnNewToYou() {
  try {
    await backend.settingsSet({ homeNewToYou: true });
    await loadSettings();
  } catch {
    toast.error("Couldn't turn it on. Try again");
  }
}

/** How many times a list still being looked for is asked about again. */
const ASK_AGAIN = 12;

/**
 * "Songs to try": null until the first part is here, then the list growing
 * in place while Platter looks. Without artists dismissed since.
 */
export function useSongsToTry(): { songs: TrySong[]; more: boolean } | null {
  const on = useSettings((s) => s.settings?.homeNewToYou !== false);
  const online = useOnline();
  const dismissed = useDismissed();
  const [data, setData] = useState<{ songs: TrySong[]; more: boolean } | null>(null);
  useEffect(() => {
    setData(null);
    if (!on || !online) return;
    let alive = true;
    void (async () => {
      for (let i = 0; alive && i < ASK_AGAIN; i++) {
        const d = await backend.songsToTry().catch(() => null);
        if (!alive) return;
        // A failed look keeps what's shown.
        const more = !!d?.more && i + 1 < ASK_AGAIN;
        setData((was) => ({ songs: d?.shown ? d.songs : (was?.songs ?? []), more }));
        if (!more) return;
      }
    })();
    return () => {
      alive = false;
    };
  }, [on, online]);
  if (!data) return null;
  const gone = new Set(dismissed.map((d) => d.mbid));
  return { ...data, songs: data.songs.filter((s) => !s.artistMbid || !gone.has(s.artistMbid)) };
}

/** Why a song is here: "Artist · like Artist", or that you play them. */
export const tryLine = (s: TrySong) => (s.because ? `${s.artist} · like ${s.because}` : `${s.artist} · you play them`);

/** Songs shown before "See more". */
const TRY_FIRST = 8;

function SongsToTry() {
  const data = useSongsToTry();
  const spots = useGetSpots();
  const tap = useTapPlays(spots);
  const [all, setAll] = useState(false);
  if (data && !data.songs.length && !data.more) return null;
  const rows = (data?.songs ?? []).map((s) => ({ ...songRow(s, tap), byline: tryLine(s) }));
  return (
    <section className="ntu-songs" aria-labelledby="ntu-songs">
      <h2 id="ntu-songs" className="section-title">
        Songs to try
      </h2>
      <p className="ntu-note">{tap ? "Tap one to get it and play it. There's another list every day." : "There's another list every day."}</p>
      <ul className="sr-list" aria-label="Songs to try" aria-busy={!data || data.more}>
        {rows.slice(0, all ? undefined : TRY_FIRST).map((r) => (
          <CatalogueRow key={r.key} row={r} lidarrReady={spots} />
        ))}
      </ul>
      {(!data || data.more) && rows.length < TRY_FIRST && <CatalogueSkeleton />}
      {rows.length > TRY_FIRST && (
        <button type="button" className="see-more" onClick={() => setAll((v) => !v)} aria-expanded={all}>
          {all ? "Show less" : "See more"}
        </button>
      )}
    </section>
  );
}

/** Home's shelf. Hidden while off, offline or empty. */
export function NewToYouShelf() {
  const data = useNewToYou();
  if (!data?.shown || data.artists.length === 0) return null;
  return (
    <Shelf title="New to you" skeletonKind="artist" onShowAll={() => nav.go({ name: "newToYou" })}>
      {data.artists.slice(0, SHELF_MAX).map((a) => (
        <ShelfItem key={a.mbid}>
          <CatalogueArtistCard artist={asArtist(a)} because={a.because[0] ?? null} onDismiss={() => {}} />
        </ShelfItem>
      ))}
    </Shelf>
  );
}

export function NewToYouPage() {
  const data = useNewToYou();
  const on = useSettings((s) => s.settings?.homeNewToYou !== false);
  const online = useOnline();
  return (
    <div className="page-pad">
      <h1 className="page-title">New to you</h1>
      {!on ? (
        <div className="empty-state" role="status">
          <h2 className="empty-state__title">New to you is off</h2>
          <p className="empty-state__text">{NEW_TO_YOU_ASK}</p>
          <Button variant="primary" onClick={() => void turnOnNewToYou()}>
            Turn on
          </Button>
        </div>
      ) : !online ? (
        <p className="ntu-empty" role="status">
          You're offline. This needs the internet.
        </p>
      ) : (
        <>
          <SongsToTry />
          <section aria-labelledby="ntu-artists">
            <h2 id="ntu-artists" className="section-title">
              Artists to try
            </h2>
            {!data ? (
              <div className="ntu-grid" aria-hidden="true">
                {Array.from({ length: 8 }, (_, i) => (
                  <CardSkeleton key={i} kind="artist" />
                ))}
              </div>
            ) : data.artists.length === 0 ? (
              <p className="ntu-empty" role="status">
                Nothing new yet. Play some more and check back.
              </p>
            ) : (
              <div className="ntu-grid" role="list" aria-label="New to you">
                {data.artists.map((a) => (
                  <div role="listitem" key={a.mbid}>
                    <CatalogueArtistCard artist={asArtist(a)} because={a.because[0] ?? null} onDismiss={() => {}} />
                  </div>
                ))}
              </div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
