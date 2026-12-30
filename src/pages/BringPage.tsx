/**
 * Bring in music from another app, laid out like a playlist page.
 *
 * The header says what came over in one sentence. Before a file: pick the
 * app for one line on getting the file, then drop it anywhere on the page
 * or choose it. The streaming app's playlists can come over at once through
 * a connected account while its data file is on the way.
 * After: liked songs found are liked and playlists made at once (missing
 * songs show greyed in those playlists until their album arrives), a line
 * for each kind of music says what's here and what isn't, and the albums to
 * get are listed like an album's songs, most loved first, with one button to
 * get them. Without Lidarr that button opens a two-field setup inline; the
 * safety check runs on its own and only red stops it.
 */
import { AlertCircle, FileUp } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type DragEvent } from "react";
import { Art } from "../components/Art";
import { Button } from "../components/Button";
import { LikedCover } from "../components/LikedCover";
import { Skeleton } from "../components/Skeleton";
import { ChipRow } from "../components/Tabs";
import { backend } from "../lib/backend";
import { failText } from "../lib/errorText";
import { BRING_CHOICES, type BringChoice } from "../lib/importStrings";
import type { BringLeaving, BringStatus, ImportSourceId } from "../lib/importTypes";
import type { LidarrReport } from "../lib/types";
import { useDomId } from "../lib/domId";
import { usePhoneForm } from "../phone/form";
import { nav } from "../stores/router";
import { updateSettings, useSettings } from "../stores/settings";
import { toast } from "../stores/toasts";
import { ACCOUNT_SOURCE, AccountSetup, useAccount } from "./AccountConnect";
import { BringAlbums, Pace } from "./BringAlbums";
import { BringOverview } from "./BringOverview";
import { useTitleStep } from "./detail";
import { errText, importChanged } from "./importShared";
import "./bring.css";

const n = (v: number) => v.toLocaleString();
const plural = (v: number, one: string, many = `${one}s`) => `${n(v)} ${v === 1 ? one : many}`;

/** Turn a source on in Settings > Library import, so re-imports and the report find it. */
function keepSource(source: ImportSourceId) {
  const on = useSettings.getState().settings?.importSources ?? [];
  if (!on.includes(source)) void updateSettings({ importSources: [...on, source] });
}

/** The page's state, loaded once and after every step. */
function useBring() {
  const [st, setSt] = useState<BringStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const load = useCallback(() => {
    backend.bringStatus().then(
      (s) => {
        setSt(s);
        setErr(null);
      },
      (e) => setErr(errText(e) || "Couldn't load what was brought over"),
    );
  }, []);
  useEffect(() => {
    load();
    // Albums arriving change the numbers.
    const un = backend.listen("library://changed", () => load());
    // So does the connected account, once it's read.
    const acc = backend.listen("streaming-account://status", (s) => {
      if (s.state !== "reading" && s.state !== "signingIn") load();
    });
    return () => {
      void un.then((f) => f());
      void acc.then((f) => f());
    };
  }, [load]);
  // While MusicBrainz picks albums, look again every few seconds.
  const picking = !!st?.albums.some((a) => a.state === "picking");
  useEffect(() => {
    if (!picking) return;
    const t = setInterval(load, 4000);
    return () => clearInterval(t);
  }, [picking, load]);
  return { st, setSt, err, load };
}

// ------------------------------------------------------------------ where from

/** The connected account. Its music comes over once it's signed in. */
function FromAccount({ onBrought, brought }: { onBrought: (s: BringStatus) => void; brought: boolean }) {
  const a = useAccount();
  const [busy, setBusy] = useState(false);
  useEffect(() => keepSource(ACCOUNT_SOURCE), []);
  // Read by an older Platter, or brought over from another device before:
  // what was taken off since would come back, so it's the user's to press.
  const waiting = !brought && !!a.status?.lastRead && a.status.state === "connected";
  const adopt = () => {
    setBusy(true);
    backend.bringAdopt(ACCOUNT_SOURCE).then(
      (s) => {
        setBusy(false);
        importChanged();
        onBrought(s);
      },
      (e) => {
        setBusy(false);
        toast.error(failText("Couldn't bring your music over", e));
      },
    );
  };
  return (
    <div className="bring-now" data-testid="bring-playlists-now">
      <p className="bring-text">
        Connect your account and your liked songs, saved albums, playlists and followed artists come over now, and stay in step.
      </p>
      <AccountSetup zip={false} />
      {waiting && (
        <Button variant="primary" disabled={busy} onClick={adopt}>
          {busy ? "Bringing it over…" : "Bring it over"}
        </Button>
      )}
    </div>
  );
}

/** The apps as chips; the picked one says how to get its file. */
function WhereFrom({ onBrought, title, sources, start = null }: { onBrought: (s: BringStatus) => void; title: string; sources: string[]; start?: BringChoice["id"] | null }) {
  const [picked, setPicked] = useState<BringChoice["id"] | null>(start);
  const choice = BRING_CHOICES.find((c) => c.id === picked) ?? null;
  return (
    <section className="detail-section bring-section" aria-labelledby="bring-where">
      <h2 id="bring-where" className="shelf__title bring-section__title">
        {title}
      </h2>
      <ChipRow label="Where from">
        {BRING_CHOICES.map((c) => (
          <button
            key={c.id}
            type="button"
            className={`chip${c.id === picked ? " is-selected" : ""}`}
            aria-pressed={c.id === picked}
            onClick={() => setPicked(c.id === picked ? null : c.id)}
          >
            {c.name}
          </button>
        ))}
      </ChipRow>
      {choice && (
        <div className="bring-how">
          {picked === "streaming" && <FromAccount onBrought={onBrought} brought={sources.includes(ACCOUNT_SOURCE)} />}
          <p className="bring-text">{choice.how}</p>
          {(choice.link || choice.note) && (
            <p className="bring-text bring-text--muted">
              {choice.link && (
                <button
                  type="button"
                  className="bring-link"
                  onClick={() => void backend.importOpenLink(choice.link!.url).catch((e) => toast.error(failText("Couldn't open the page", e)))}
                >
                  {choice.link.label}
                </button>
              )}
              {choice.note ? ` ${choice.note}` : ""}
            </p>
          )}
        </div>
      )}
    </section>
  );
}

// ------------------------------------------------------------------ what left there

/** A list in the account lost more songs than go without asking. */
function Leaving({ l, onSettled }: { l: BringLeaving; onSettled: (s: BringStatus) => void }) {
  const [busy, setBusy] = useState(false);
  const settle = (remove: boolean) => {
    setBusy(true);
    backend.bringLeaving(l.target, remove).then(onSettled, (e) => {
      setBusy(false);
      toast.error(failText(remove ? "Couldn't take them off" : "Couldn't keep them", e));
    });
  };
  const it = l.songs === 1 ? "it" : "them";
  return (
    <div className="bring-leaving" role="group" aria-label={l.name ?? "Liked songs"}>
      <p className="bring-text">
        {l.name
          ? `${n(l.songs)} of the ${n(l.of)} songs in ${l.name} were taken off in your account.`
          : `${n(l.songs)} of your ${n(l.of)} liked songs aren't liked in your account any more.`}{" "}
        Take {it} off here too? The files stay in your library.
      </p>
      <div className="bring-leaving__actions">
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => settle(true)}>
          Take {it} off
        </Button>
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => settle(false)}>
          Keep {it}
        </Button>
      </div>
    </div>
  );
}

// ------------------------------------------------------------------ the lists

function Playlists({ st }: { st: BringStatus }) {
  return (
    <section className="detail-section bring-section" aria-labelledby="bring-lists">
      <h2 id="bring-lists" className="shelf__title bring-section__title">
        Playlists
      </h2>
      <ul className="bring-rows" aria-label="Playlists brought over">
        {st.lists.map((l) => (
          <li key={l.importId}>
            <button
              type="button"
              className="bring-row bring-row--button"
              onClick={() => nav.go(l.playlistId && !l.gone ? { name: "playlist", id: l.playlistId } : { name: "import", view: `list:${l.importId}` })}
            >
              <Art path={l.thumb} size={40} kind="playlist" monogram={l.name} className="bring-row__art" />
              <span className="bring-row__text">
                <span className="bring-row__title truncate">{l.name}</span>
                <span className="bring-row__sub truncate">
                  {l.gone ? "You deleted it" : l.playlistId ? `${n(l.found)} of ${n(l.total)} here` : "Made once a song arrives"}
                </span>
              </span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

// ------------------------------------------------------------------ Lidarr

/** The two-field Lidarr setup, inline. The safety check runs on its own. */
function LidarrInline({ onReady }: { onReady: () => void }) {
  const id = useDomId();
  const saved = useSettings((s) => s.settings?.lidarrUrl ?? "");
  const [url, setUrl] = useState(saved);
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [red, setRed] = useState<LidarrReport["findings"]>([]);
  const [error, setError] = useState<string | null>(null);
  // The button that opened it may be far down the page.
  const first = useRef<HTMLInputElement>(null);
  useEffect(() => {
    first.current?.focus({ preventScroll: true });
    first.current?.scrollIntoView?.({ block: "center" });
  }, []);
  useEffect(() => {
    if (saved) return;
    backend.bringLidarrGuesses().then(
      (g) => setUrl((u) => u || g[0] || ""),
      () => {},
    );
  }, [saved]);
  const connect = async () => {
    setBusy(true);
    setError(null);
    setRed([]);
    try {
      const address = url.trim().replace(/\/+$/, "");
      if (address !== saved) await updateSettings({ lidarrUrl: address });
      await backend.lidarrKeySet(key.trim());
      const report = await backend.lidarrCheck();
      const stops = report.findings.filter((f) => f.level === "red" && !f.protectedOnly);
      if (stops.length) {
        setRed(stops);
      } else {
        setKey("");
        onReady();
      }
    } catch (e) {
      setError(errText(e) || "Couldn't reach Lidarr");
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="bring-lidarr"
      aria-labelledby={`${id}-h`}
      onSubmit={(e) => {
        e.preventDefault();
        void connect();
      }}
    >
      <p id={`${id}-h`} className="bring-lidarr__lead">
        Platter gets albums through Lidarr on your server. Two things and it's set up.
      </p>
      <label className="bring-field">
        <span className="bring-field__label">Address</span>
        <input
          ref={first}
          type="url"
          className="setting-text"
          value={url}
          onChange={(e) => setUrl(e.target.value)}
          placeholder="http://192.168.x.x:8686"
          spellCheck={false}
          autoComplete="off"
          required
        />
      </label>
      <label className="bring-field">
        <span className="bring-field__label">API key</span>
        <input
          type="password"
          className="setting-text"
          value={key}
          onChange={(e) => setKey(e.target.value)}
          placeholder="Lidarr: Settings, General, API Key"
          spellCheck={false}
          autoComplete="off"
          required
        />
      </label>
      <Button type="submit" variant="primary" disabled={busy || !url.trim() || !key.trim()}>
        {busy ? "Checking Lidarr…" : "Connect"}
      </Button>
      {error && (
        <p className="bring-problem" role="alert">
          <AlertCircle size={16} aria-hidden="true" /> {error}
        </p>
      )}
      {red.length > 0 && (
        <div className="bring-problem" role="alert">
          <AlertCircle size={16} aria-hidden="true" />
          <div>
            <p>Lidarr needs a change before Platter asks it for anything:</p>
            <ul>
              {red.map((f) => (
                <li key={f.id}>
                  <strong>{f.title}</strong> {f.fix ?? f.detail}
                </li>
              ))}
            </ul>
            <button type="button" className="bring-link" onClick={() => nav.go({ name: "settings", page: "lidarr" })}>
              Open Lidarr settings
            </button>
          </div>
        </div>
      )}
    </form>
  );
}

// ------------------------------------------------------------------ page

const TITLE = "Bring music over";

export function BringPage() {
  const { st, setSt, err, load } = useBring();
  const { header, column, step, compact } = useTitleStep(TITLE);
  const phone = usePhoneForm((x) => x.phone);
  const [dragging, setDragging] = useState(false);
  const [reading, setReading] = useState(false);
  /** What to get once Lidarr is set up, while its two fields are open. */
  const [setup, setSetup] = useState<"main" | "singles" | null>(null);
  const [asking, setAsking] = useState(false);
  const depth = useRef(0);
  const brought = (s: BringStatus) => {
    setSt(s);
    if (!s.summary.sources.length) load();
  };
  const take = async (what: () => Promise<BringStatus>, failWhat: string) => {
    setReading(true);
    try {
      const s = await what();
      s.summary.sources.forEach(keepSource);
      importChanged();
      setSt(s);
    } catch (x) {
      toast.error(failText(failWhat, x, 400));
    } finally {
      setReading(false);
    }
  };
  const choose = async () => {
    let path: string | null;
    try {
      path = await backend.importChoose(false);
    } catch (e) {
      toast.error(failText("Couldn't open the picker", e));
      return;
    }
    if (path) await take(() => backend.bringRead(path), "Couldn't bring that file in");
  };
  const onDrop = async (e: DragEvent) => {
    e.preventDefault();
    depth.current = 0;
    setDragging(false);
    const files = [...e.dataTransfer.files];
    if (!files.length) return;
    if (files.length > 1) {
      toast.error("Drop one file at a time: the zip, the library file or one list.");
      return;
    }
    const f = files[0];
    await take(async () => backend.bringReadDropped(new Uint8Array(await f.arrayBuffer()), f.name), `Couldn't bring ${f.name} in`);
  };
  const get = (keys: string[] | null, singles = false) => {
    setAsking(true);
    backend.bringGet(keys, singles).then(
      (s) => {
        setAsking(false);
        setSetup(null);
        setSt(s);
      },
      (e) => {
        setAsking(false);
        // Lidarr may be set up now even so: the buttons are back to try again.
        setSetup(null);
        load();
        toast.error(failText("Couldn't ask for the albums", e, 400));
      },
    );
  };
  const sum = st?.summary;
  /** Signed in, with the account not read yet: nothing to show so far. */
  const unread = !!sum && sum.sources.join() === ACCOUNT_SOURCE && !sum.songs.total && !sum.saved.total && !sum.plays;
  // The first read may have been cut off without a word: look again a few
  // times, no more, as each look may be a message to the server.
  useEffect(() => {
    if (!unread) return;
    const looks = [2, 10, 30].map((min) => setTimeout(load, min * 60_000));
    return () => looks.forEach(clearTimeout);
  }, [unread, load]);
  const some = !!sum && sum.sources.length > 0 && !unread;
  const sent = st?.sent;
  const done: string[] = [];
  if (sent?.liked) done.push(`Liked ${plural(sent.liked, "song")}`);
  if (sent?.playlistsMade) done.push(`made ${plural(sent.playlistsMade, "playlist")}`);
  if (sent?.songsAdded && !sent.playlistsMade) done.push(`added ${plural(sent.songsAdded, "song")} to your playlists`);
  if (sent?.removed) done.push(`${done.length ? "took" : "Took"} off ${plural(sent.removed, "song")}`);
  const toGet = st?.progress.toGet ?? 0;
  /** Get was pressed before: new albums may come by themselves from then on. */
  const asked = !!st && st.progress.onTheWay + st.progress.notFound > 0;
  const unsure = st?.summary.unsure ?? 0;
  const headLines = (
    <>
      {!st && !err ? (
        <Skeleton width="40%" height={14} />
      ) : some ? (
        <>
          <p className="bring-head__line" data-testid="bring-sentence">
            {st!.summary.sentence}
          </p>
          {done.length > 0 && (
            <p className="bring-head__done detail-header__muted" role="status">
              {done.join(" and ")}.
            </p>
          )}
        </>
      ) : (
        <p className="bring-head__line">Your likes and playlists come over, and Lidarr gets what your library is missing.</p>
      )}
    </>
  );
  return (
    <div
      className={`detail bring-page${dragging ? " is-dragging" : ""}`}
      data-testid="bring-page"
      onDragEnter={(e) => {
        if (!e.dataTransfer.types.includes("Files")) return;
        depth.current += 1;
        setDragging(true);
      }}
      onDragOver={(e) => {
        if (e.dataTransfer.types.includes("Files")) e.preventDefault();
      }}
      onDragLeave={() => {
        depth.current = Math.max(0, depth.current - 1);
        if (!depth.current) setDragging(false);
      }}
      onDrop={(e) => void onDrop(e)}
    >
      {phone ? (
        <header className="ph-playlist__head bring-phone-head">
          <div className="ph-playlist__cover">
            <LikedCover size={176} icon="bring" />
          </div>
          <h1 className="ph-playlist__title">{TITLE}</h1>
          {headLines}
        </header>
      ) : (
        <header ref={header} className={`detail-header ${compact ? "detail-header--compact" : ""}`}>
          <div className="detail-header__art">
            <LikedCover size={compact ? 130 : 232} icon="bring" />
          </div>
          <div ref={column} className="detail-header__text">
            <span className="detail-header__type">From another app</span>
            <h1 className="detail-header__title" data-step={step}>
              {TITLE}
            </h1>
            {headLines}
          </div>
        </header>
      )}
      <div className={phone ? "bring-phone-body" : "detail-body"}>
        <div className="action-row bring-actions">
          {some && toGet > 0 && !setup && (
            <Button variant="primary" size="lg" disabled={asking} onClick={() => (st!.lidarr.ready ? get(null) : setSetup("main"))}>
              {asking ? "Asking…" : `Get the ${plural(toGet, "album")}`}
            </Button>
          )}
          <Button
            variant={some && toGet > 0 ? "secondary" : "primary"}
            size={some && toGet > 0 ? "md" : "lg"}
            icon={<FileUp size={16} />}
            disabled={reading}
            onClick={() => void choose()}
          >
            {reading ? "Reading and matching…" : "Choose file"}
          </Button>
          <span className="bring-actions__hint" data-testid="bring-drop">
            or drop it anywhere on this page
          </span>
        </div>
        {some && toGet > 0 && !setup && (!st!.lidarr.practiceUntil || !asked) && (
          <p className="bring-text bring-text--muted bring-pace" data-testid="bring-pace">
            {!st!.lidarr.practiceUntil && <Pace albums={toGet} />} {!asked && "Nothing is asked for until you press Get."}
          </p>
        )}
        {setup && <LidarrInline onReady={() => get(null, setup === "singles")} />}
        {err && (
          <p className="bring-problem" role="alert">
            <AlertCircle size={16} aria-hidden="true" /> {err}
          </p>
        )}
        {unsure > 0 && (
          <p className="bring-text bring-text--muted bring-unsure">
            {plural(unsure, "song")} might be in your library under another version.{" "}
            <button type="button" className="bring-link" onClick={() => nav.go({ name: "import" })}>
              Check {unsure === 1 ? "it" : "them"}
            </button>
          </p>
        )}
        {st?.leaving.map((l) => <Leaving key={l.target} l={l} onSettled={setSt} />)}
        {st && !some && <WhereFrom onBrought={brought} title="Where's your music now?" sources={st.summary.sources} start={unread ? "streaming" : null} />}
        {some && <BringOverview st={st} />}
        {some && st.albums.length > 0 && (
          <BringAlbums st={st} asking={asking} onGet={(k) => get([k])} onGetSingles={() => (st.lidarr.ready ? get(null, true) : setSetup("singles"))} />
        )}
        {some && st.lists.length > 0 && <Playlists st={st} />}
        {some && <WhereFrom onBrought={brought} title="Bring in more" sources={st.summary.sources} />}
      </div>
      {(dragging || reading) && (
        <div className="bring-overlay" role="status">
          <FileUp size={40} aria-hidden="true" />
          <span>{reading ? "Reading and matching to your library…" : "Drop to bring it in"}</span>
        </div>
      )}
    </div>
  );
}
