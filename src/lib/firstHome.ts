/**
 * Home's content, asked for the moment the page's script runs: by the time
 * the shell has mounted and Home wants it, the answer is there, so the first
 * thing drawn is Home itself and not its loading state.
 */
import { backend } from "./backend";
import type { HomeData } from "./types";

/** Asked longer ago than this (signing in came first), Home asks again. */
export const FIRST_HOME_MS = 3_000;

let early: { at: number; data: Promise<HomeData> } | null = null;

/** Call once, as early as possible. */
export function askForHome(): void {
  const data = backend.home();
  // Whoever takes it handles a failure; if nobody does, it doesn't matter.
  data.catch(() => {});
  early = { at: performance.now(), data };
}

/** The early answer for the first caller, a fresh one after that. */
export function homeData(): Promise<HomeData> {
  const first = early;
  early = null;
  if (!first || performance.now() - first.at > FIRST_HOME_MS) return backend.home();
  return first.data.catch(() => backend.home());
}
