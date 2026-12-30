/**
 * New to you on the phone: songs to try (another list every day, a tap gets
 * one and plays it), then artists like the ones you play most that aren't in
 * your library, each with why and Not interested.
 */
import { X } from "lucide-react";
import { useState } from "react";
import { dismissArtist, useOnline } from "../../pages/catalogue";
import { NEW_TO_YOU_ASK, tryLine, turnOnNewToYou, useNewToYou, useSongsToTry } from "../../pages/NewToYou";
import { useGetSpots } from "../../pages/lidarrShared";
import { useTapPlays } from "../../pages/SearchCatalogue";
import { nav } from "../../stores/router";
import { useSettings } from "../../stores/settings";
import { CataloguePhoto, Empty, GhostRows, PageFrame, Row } from "./kit";
import { CatalogueSongRow } from "./Search";

/** Songs shown before "Show more". */
const FIRST = 10;

function SongsToTry() {
  const data = useSongsToTry();
  const tapPlays = useTapPlays(useGetSpots());
  const [all, setAll] = useState(false);
  if (data && !data.songs.length && !data.more) return null;
  const songs = data?.songs ?? [];
  return (
    <section aria-label="Songs to try">
      <h2 className="ph-section-title">Songs to try</h2>
      {songs.length > 0 && (
        <ul className="ph-rows" aria-label="Songs to try">
          {songs.slice(0, all ? undefined : FIRST).map((s) => (
            <CatalogueSongRow key={s.recordingId + s.title} song={s} tapPlays={tapPlays} sub={tryLine(s)} />
          ))}
        </ul>
      )}
      {(!data || data.more) && songs.length < FIRST && <GhostRows n={songs.length ? 2 : 5} />}
      {songs.length > FIRST && (
        <button type="button" className="ph-pill ph-ntu__more" onClick={() => setAll((v) => !v)} aria-expanded={all}>
          {all ? "Show fewer" : "Show more"}
        </button>
      )}
    </section>
  );
}

export function PhoneNewToYou() {
  const data = useNewToYou();
  const on = useSettings((s) => s.settings?.homeNewToYou !== false);
  const online = useOnline();
  const tapPlays = useTapPlays(useGetSpots());
  return (
    <PageFrame name="newToYou" title="New to you" lede={on ? `Songs and artists like the ones you play most.${tapPlays ? " Tap a song to get it and play it." : ""} Another list of songs every day.` : undefined}>
      {!on ? (
        <Empty
          title="New to you is off"
          text={NEW_TO_YOU_ASK}
          action={
            <button type="button" className="ph-pill is-primary" onClick={() => void turnOnNewToYou()}>
              Turn on
            </button>
          }
        />
      ) : !online ? (
        <Empty title="You're offline" text="This needs the internet." />
      ) : (
        <>
          <SongsToTry />
          <section aria-label="Artists to try">
            <h2 className="ph-section-title">Artists to try</h2>
            {!data ? (
              <GhostRows />
            ) : data.artists.length === 0 ? (
              <Empty title="Nothing new yet" text="Play some more and check back." />
            ) : (
              <ul className="ph-rows" aria-label="New to you">
                {data.artists.map((a) => (
                  <Row
                    key={a.mbid}
                    art={<CataloguePhoto mbid={a.mbid} name={a.name} size={56} />}
                    title={a.name}
                    sub={a.because[0] ? `Because you play ${a.because[0]}` : "Not in your library"}
                    onOpen={() => nav.go({ name: "catalogueArtist", mbid: a.mbid })}
                    end={
                      <button type="button" className="ph-icon-btn" aria-label={`Not interested in ${a.name}`} onClick={() => dismissArtist({ mbid: a.mbid, name: a.name })}>
                        <X size={20} aria-hidden="true" />
                      </button>
                    }
                  />
                ))}
              </ul>
            )}
          </section>
        </>
      )}
    </PageFrame>
  );
}
