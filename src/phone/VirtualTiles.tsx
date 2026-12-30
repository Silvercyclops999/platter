/**
 * A long grid of tiles on the phone (the Library as a grid): only the rows
 * of tiles near the screen are drawn, with a spacer above and below keeping
 * the page as tall as the whole grid. The tiles stay in the page's own CSS
 * grid, so a row is as tall as its tallest tile, and each row's real height
 * is measured as it is drawn. A short grid is drawn whole.
 */
import { observeElementRect, useVirtualizer, type Virtualizer } from "@tanstack/react-virtual";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

/** Grids up to this many tiles are drawn whole. */
export const VIRTUAL_TILES_FROM = 40;

/** What a tile's title and line under it take, on top of its square cover. */
const TEXT_PX = 46;

function observeNonEmptyRect(instance: Virtualizer<HTMLElement, HTMLElement>, cb: (rect: { width: number; height: number }) => void) {
  return observeElementRect(instance, (rect) => cb(rect.height > 0 ? rect : (instance.options.initialRect ?? rect)));
}

export interface VirtualTilesProps {
  count: number;
  columns: number;
  /** The space between rows and between columns (px), as the grid's CSS has it. */
  gap: { row: number; column: number };
  className: string;
  label: string;
  /** One tile's content; the list item around it is drawn here. */
  renderTile: (index: number) => ReactNode;
  tileKey: (index: number) => string;
}

export function VirtualTiles(props: VirtualTilesProps) {
  const { count, className, label, renderTile, tileKey } = props;
  if (count > VIRTUAL_TILES_FROM) return <Windowed {...props} />;
  return (
    <ul className={className} aria-label={label}>
      {Array.from({ length: count }, (_, i) => (
        <li key={tileKey(i)}>{renderTile(i)}</li>
      ))}
    </ul>
  );
}

function Windowed({ count, columns, gap, className, label, renderTile, tileKey }: VirtualTilesProps) {
  const list = useRef<HTMLUListElement>(null);
  const [page, setPage] = useState<HTMLElement | null>(null);
  const [box, setBox] = useState({ top: 0, width: 0 });

  useLayoutEffect(() => {
    const el = list.current;
    if (!el) return;
    const sc = el.closest<HTMLElement>(".ph-page");
    setPage(sc);
    const measure = () => {
      const top = sc ? el.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop : 0;
      const width = el.clientWidth;
      setBox((b) => (Math.abs(b.top - top) < 1 && b.width === width ? b : { top, width }));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const rows = Math.ceil(count / columns);
  const tile = box.width > 0 ? (box.width - gap.column * (columns - 1)) / columns : 160;
  const v = useVirtualizer<HTMLElement, HTMLElement>({
    count: rows,
    getScrollElement: () => page,
    estimateSize: () => tile + TEXT_PX,
    gap: gap.row,
    overscan: 3,
    scrollMargin: box.top,
    initialRect: { width: 390, height: 900 },
    observeElementRect: observeNonEmptyRect,
  });
  // A turned phone or another number of columns: every row is another height.
  useEffect(() => v.measure(), [tile, columns, v]);

  const shown = v.getVirtualItems();
  const first = shown[0];
  const last = shown[shown.length - 1];
  // The grid's own gap follows the spacer above and comes before the one below.
  const before = first ? first.start - box.top - gap.row : 0;
  const after = last ? v.getTotalSize() - (last.end - box.top) - gap.row : 0;
  return (
    <ul ref={list} className={className} aria-label={label}>
      {before > 0 && <li aria-hidden="true" className="ph-tiles-spacer" style={{ height: before }} />}
      {shown.flatMap((r) =>
        Array.from({ length: Math.min(columns, count - r.index * columns) }, (_, c) => {
          const i = r.index * columns + c;
          return (
            // Every tile is as tall as its row, so the first one measures it.
            <li key={tileKey(i)} aria-setsize={count} aria-posinset={i + 1} {...(c === 0 ? { ref: v.measureElement, "data-index": r.index } : {})}>
              {renderTile(i)}
            </li>
          );
        }),
      )}
      {after > 0 && <li aria-hidden="true" className="ph-tiles-spacer" style={{ height: after }} />}
    </ul>
  );
}
