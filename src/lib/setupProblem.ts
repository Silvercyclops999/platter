/**
 * Signed in, with nothing to connect to (`AuthStatus.problem`): the words
 * for it, and looking again on a timer and on a press. Shared by the
 * computer's and the phone's screens.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { backend } from "./backend";
import type { AuthStatus } from "./types";

/** How often the screen asks Plex again by itself. */
export const LOOK_AGAIN_MS = 30_000;

export interface SetupProblemWords {
  title: string;
  lead: string;
  steps: string[];
  waiting: string;
  retry: string;
}

export function setupProblemWords(problem: NonNullable<AuthStatus["problem"]>, username: string | null, device: "computer" | "phone"): SetupProblemWords {
  const signedIn = username ? `You're signed in as ${username}` : "You're signed in";
  if (problem === "noServerList")
    return {
      title: "Couldn't get your servers",
      lead: `${signedIn}, but plex.tv didn't answer, so Platter doesn't know your servers yet. Check that this ${device} is online.`,
      steps: [],
      waiting: "Platter keeps trying by itself.",
      retry: "Try again",
    };
  return {
    title: "No music server on this account",
    lead: `${signedIn}, but this Plex account has no server, of its own or shared with it.`,
    steps: [
      `Someone else has the music? Ask them to share their Plex music library with ${username ?? "your account"}.`,
      "The music is on your own computer? Install Plex Media Server there and add a Music library.",
    ],
    waiting: "Platter checks again every half a minute, and your music shows up by itself.",
    retry: "Look again",
  };
}

/** Looks again every [`LOOK_AGAIN_MS`] while shown, and when pressed. */
export function useSetupProblem(): { looking: boolean; lookAgain: () => void } {
  const [looking, setLooking] = useState(false);
  const busy = useRef(false);
  const lookAgain = useCallback(() => {
    if (busy.current) return;
    busy.current = true;
    setLooking(true);
    void backend
      .serverCheckNow()
      .catch(() => undefined)
      .finally(() => {
        busy.current = false;
        setLooking(false);
      });
  }, []);
  useEffect(() => {
    const t = window.setInterval(() => {
      if (!busy.current) void backend.serverCheckNow().catch(() => undefined);
    }, LOOK_AGAIN_MS);
    return () => window.clearInterval(t);
  }, []);
  return { looking, lookAgain };
}
