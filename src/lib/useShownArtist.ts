import { useEffect } from "react";
import { useRouter } from "../stores/router";
import { isCreditId } from "./credits";

/**
 * An artist under two names has one page. When `id` is the other name, the
 * page it answered with (`shown`) takes its place, so following, playing and
 * Back all mean the one artist.
 */
export function useShownArtist(id: string, shown: string | undefined, era?: string) {
  useEffect(() => {
    if (!shown || shown === id || isCreditId(id)) return;
    const r = useRouter.getState();
    const at = r.entries[r.index]?.route;
    if (at?.name === "artist" && at.id === id) r.replace({ name: "artist", id: shown, ...(era ? { era } : {}) });
  }, [id, shown, era]);
}
