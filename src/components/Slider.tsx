import { useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";

/** What caused a commit: a pointer press, a pointer release, or a key. */
export type CommitCause = "press" | "release" | "key";

export interface SliderProps {
  /** Accessible name, e.g. "Seek" or "Volume". */
  label: string;
  value: number;
  min?: number;
  max: number;
  /** Arrow-key step. */
  step?: number;
  /** PageUp/PageDown step. Defaults to 10% of the range. */
  pageStep?: number;
  /** Called continuously while dragging / on each key press. */
  onChange?: (v: number) => void;
  /**
   * Called when the user lets go (pointer up) and on each key press. With
   * `commitOnPress` it is also called as soon as the pointer goes down.
   */
  onCommit?: (v: number, cause: CommitCause) => void;
  /** Commit on pointer press too, not only on release (the seek bar). */
  commitOnPress?: boolean;
  /** aria-valuetext, e.g. "1:02 of 3:45". */
  valueText?: (v: number) => string;
  disabled?: boolean;
  className?: string;
  /** Optional buffered amount, drawn behind the fill (seek bar). */
  buffered?: number;
  /**
   * Right-click or Alt+click at a point, with the value there. When set, those
   * don't move the slider (the seek bar's A-B loop points).
   */
  onAltPress?: (v: number) => void;
  /** Keys the slider doesn't handle itself (e.g. Escape). */
  onOtherKey?: (e: KeyboardEvent<HTMLDivElement>) => void;
  /**
   * What the value is of (the seek bar: the song). A drag in progress when it
   * changes, or when the range changes, is dropped rather than applied to
   * the new one.
   */
  resetKey?: string | number | null;
  /** Values marked with a small tick on the track (the seek bar's moments). */
  marks?: number[];
}

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/**
 * Horizontal slider for seek and volume. Keyboard: arrows (step),
 * PageUp/PageDown (pageStep), Home/End. Hovering or focusing shows the thumb
 * at the current value and the accent fill; dragging holds a local value
 * until release. Escape doesn't cancel a drag.
 */
export function Slider({
  label,
  value,
  min = 0,
  max,
  step = 1,
  pageStep,
  onChange,
  onCommit,
  commitOnPress,
  valueText,
  disabled,
  className = "",
  buffered,
  onAltPress,
  onOtherKey,
  resetKey = null,
  marks,
}: SliderProps) {
  const trackRef = useRef<HTMLDivElement>(null);
  const [held, setHeld] = useState<{ v: number; key: string | number | null; min: number; max: number } | null>(null);
  // A drag only counts for the song and range it started on.
  const drag = held && held.key === resetKey && held.min === min && held.max === max ? held.v : null;
  const setDrag = (v: number | null) => setHeld(v === null ? null : { v, key: resetKey, min, max });
  const shown = drag ?? value;
  const range = max - min || 1;
  const pct = clamp(((shown - min) / range) * 100, 0, 100);
  const bufPct = buffered != null ? clamp(((buffered - min) / range) * 100, 0, 100) : null;

  const fromPointer = (clientX: number) => {
    const r = trackRef.current!.getBoundingClientRect();
    const ratio = r.width > 0 ? clamp((clientX - r.left) / r.width, 0, 1) : 0;
    return min + ratio * range;
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (disabled || e.button !== 0) return;
    e.preventDefault();
    (e.currentTarget as HTMLElement).focus();
    if (e.altKey && onAltPress) {
      onAltPress(fromPointer(e.clientX));
      return;
    }
    e.currentTarget.setPointerCapture?.(e.pointerId);
    const v = fromPointer(e.clientX);
    setDrag(v);
    onChange?.(v);
    if (commitOnPress) onCommit?.(v, "press");
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (disabled || drag == null) return;
    const v = fromPointer(e.clientX);
    setDrag(v);
    onChange?.(v);
  };
  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    if (drag == null) {
      // A drag dropped by a song change: let go without seeking.
      if (held) setHeld(null);
      return;
    }
    const v = fromPointer(e.clientX);
    setDrag(null);
    onCommit?.(v, "release");
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (disabled) return;
    const big = pageStep ?? range / 10;
    let next: number | null = null;
    switch (e.key) {
      case "ArrowRight":
      case "ArrowUp":
        next = value + step;
        break;
      case "ArrowLeft":
      case "ArrowDown":
        next = value - step;
        break;
      case "PageUp":
        next = value + big;
        break;
      case "PageDown":
        next = value - big;
        break;
      case "Home":
        next = min;
        break;
      case "End":
        next = max;
        break;
    }
    if (next == null) {
      onOtherKey?.(e);
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    next = clamp(next, min, max);
    onChange?.(next);
    onCommit?.(next, "key");
  };

  return (
    <div
      role="slider"
      tabIndex={disabled ? -1 : 0}
      aria-label={label}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={Math.round(shown * 1000) / 1000}
      aria-valuetext={valueText?.(shown)}
      aria-disabled={disabled || undefined}
      className={`slider ${drag != null ? "is-dragging" : ""} ${disabled ? "is-disabled" : ""} ${className}`}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={() => {
        // The drag ends where it last was; nothing is cancelled.
        if (drag == null) return;
        setDrag(null);
        onCommit?.(drag, "release");
      }}
      onKeyDown={onKeyDown}
      onContextMenu={
        onAltPress
          ? (e: MouseEvent<HTMLDivElement>) => {
              e.preventDefault();
              e.stopPropagation();
              if (disabled) return;
              (e.currentTarget as HTMLElement).focus();
              onAltPress(fromPointer(e.clientX));
            }
          : undefined
      }
    >
      <div className="slider__track" ref={trackRef}>
        {bufPct != null && <div className="slider__buffer" style={{ width: `${bufPct}%` }} />}
        {/* Moved, never resized: a bar that follows a song asks for no new layout. */}
        <div className="slider__played">
          <div className="slider__fill" style={{ transform: `translateX(${pct - 100}%)` }} />
        </div>
        {marks?.map((m) => (
          <div key={m} className="slider__mark" aria-hidden="true" style={{ left: `${clamp(((m - min) / range) * 100, 0, 100)}%` }} />
        ))}
        <div className="slider__at" style={{ transform: `translateX(${pct}%)` }}>
          <div className="slider__thumb" />
        </div>
      </div>
    </div>
  );
}
