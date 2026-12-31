/**
 * Words and order for signing in and choosing a server, shared by the
 * computer's and the phone's sign-in screens.
 */
import type { AppError, ServerInfo } from "./types";

/** Plain words for a sign-in that couldn't even start. */
export function signInStartError(e: unknown): string {
  const err = e as Partial<AppError> | null;
  if (err?.kind === "network" || !err?.message) return "Platter couldn't reach plex.tv. Check that you're online, then try again.";
  return err.message;
}

/** The servers in the order to offer them: online first, then the ones with music, then your own. */
export function serverOrder(list: ServerInfo[]): ServerInfo[] {
  const rank = (s: ServerInfo) => (s.online ? 0 : 4) + (s.hasMusic === false ? 2 : 0) + (s.owned ? 0 : 1);
  return [...list].sort((a, b) => rank(a) - rank(b));
}

/** The second line of a server in the list: whose it is and whether it has music. */
export function serverNote(s: ServerInfo): string {
  const whose = s.owned ? "Your server" : "Shared with you";
  if (!s.online) return `${whose}, offline right now`;
  if (s.hasMusic === true) return `${whose}, has music`;
  if (s.hasMusic === false) return `${whose}, no music library`;
  return whose;
}
