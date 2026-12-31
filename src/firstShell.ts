/**
 * The shell the first page needs, loaded with the app instead of after it.
 * An app build knows whether it's for a phone or a computer, and
 * vite.config.ts puts `firstShell.phone.ts` or `firstShell.computer.ts` here,
 * so opening the app reads one file instead of fetching dozens once the first
 * has run. This empty one is for the browser, which can be either: there the
 * shell loads when `App` asks for it.
 */
export {};
