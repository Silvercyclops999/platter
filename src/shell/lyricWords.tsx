/**
 * Word by word lyrics, shared by the computer's lyrics view and the
 * phone's: which line and word are playing, and the current line drawn word by word with the sung words lit.
 * Lines without word timing show whole, lit by line.
 */
import { useCallback, useEffect, useState } from "react";
import { usePageVisible } from "../design/pageVisibility";
import type { LyricLine, LyricWord } from "../lib/types";
import { currentLineIndex, currentPositionMs, currentWordIndex, followPlayhead, setPlayhead } from "./lyrics";

/** Which line and word are playing, looked at again the moment the next one starts. */
export function usePlayhead(lines: LyricLine[]): { line: number; word: number; jump: (ms: number) => void } {
  const [pos, setPos] = useState({ line: -1, word: -1 });
  const measure = useCallback(() => {
    const ms = currentPositionMs();
    const line = currentLineIndex(lines, ms);
    const word = line >= 0 ? currentWordIndex(lines[line].words, ms) : -1;
    setPos((p) => (p.line === line && p.word === word ? p : { line, word }));
  }, [lines]);
  // Hidden, the position ticks alone keep the line right.
  const visible = usePageVisible();
  useEffect(() => followPlayhead(lines, measure, visible), [lines, measure, visible]);
  // Everything following the playhead looks again at once.
  const jump = useCallback((ms: number) => setPlayhead(ms), []);
  return { ...pos, jump };
}

/** A line's words, the ones up to `word` lit (`is-sung`). */
export function LyricWords({ words, word }: { words: LyricWord[]; word: number }) {
  return (
    <>
      {words.map((w, j) => (
        <span key={j} className={`lyrics__word ${j <= word ? "is-sung" : ""}`}>
          {w.text}
        </span>
      ))}
    </>
  );
}
