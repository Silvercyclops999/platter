/**
 * The release radar as the UI sees it: the page (Home's shelf reads the same
 * list), read again on `radar://changed`.
 */
import { useEffect, useState } from "react";
import { backend } from "../lib/backend";
import type { FollowStatus, RadarPage } from "../lib/types";
import { useLidarrReady } from "../pages/lidarrShared";
import { useSettings } from "./settings";
import { useSocial } from "./social";

/** The radar page; null while it loads (or when it can't be read). Read again when it changes. */
export function useRadar(): { page: RadarPage | null; reload: () => void } {
  const on = useSettings((s) => s.settings?.releaseRadar !== false);
  const home = useSettings((s) => s.settings?.lidarrUrl);
  const [version, setVersion] = useState(0);
  const [page, setPage] = useState<RadarPage | null>(null);
  useEffect(() => {
    let un: (() => void) | undefined;
    let alive = true;
    backend.listen("radar://changed", () => setVersion((v) => v + 1)).then((u) => (alive ? (un = u) : u()));
    return () => {
      alive = false;
      un?.();
    };
  }, []);
  useEffect(() => {
    let alive = true;
    backend.releaseRadar().then(
      (p) => alive && setPage(p),
      () => alive && setPage(null),
    );
    return () => {
      alive = false;
    };
  }, [on, home, version]);
  return { page, reload: () => setVersion((v) => v + 1) };
}

/**
 * Whether a followed artist's new music comes in by itself, and if not why,
 * in one line. Null while it loads or when the artist isn't followed. Read
 * again when the follow, the settings or the radar change.
 */
export function useFollowStatus(id: string, following: boolean): FollowStatus | null {
  const settings = useSettings((s) => s.settings);
  const justShow = useSocial((s) => s.follows.find((f) => f.id === id)?.justShow);
  const [version, setVersion] = useState(0);
  const lidarr = useLidarrReady();
  // Kept with the artist it's for, so another artist's line never shows.
  const [status, setStatus] = useState<{ id: string; status: FollowStatus } | null>(null);
  useEffect(() => {
    let un: (() => void) | undefined;
    let alive = true;
    backend.listen("radar://changed", () => setVersion((v) => v + 1)).then((u) => (alive ? (un = u) : u()));
    return () => {
      alive = false;
      un?.();
    };
  }, []);
  useEffect(() => {
    if (!following) {
      setStatus(null);
      return;
    }
    let alive = true;
    backend.followStatus(id).then(
      (s) => alive && setStatus(s.followed ? { id, status: s } : null),
      () => alive && setStatus(null),
    );
    return () => {
      alive = false;
    };
  }, [id, following, justShow, settings, lidarr, version]);
  return following && status?.id === id ? status.status : null;
}
