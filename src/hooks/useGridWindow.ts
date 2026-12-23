import {
  startTransition,
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type RefObject,
} from "react";
import { probe } from "@/lib/scrollProbe";

/** Row windowing for a `repeat(auto-fill, minmax(W, 1fr))` card grid, or
 *  (with no `minColumnWidth`) a single-column list of variable-height
 *  rows: only the rows near the viewport mount; the rows above and below
 *  are stood in for by two spacers inside the grid element (its ::before
 *  and ::after — see `padStyle`), so the scrollbar, scroll offsets, and
 *  everything that measures the grid see the full height.
 *
 *  Row heights are measured from the rendered rows (every card in a grid
 *  row spans the same subgrid tracks, so one card per row is the row) and
 *  remembered; rows never rendered use the median measured height as the
 *  estimate, which self-corrects as they scroll in. Column count follows
 *  the same arithmetic CSS uses for auto-fill, read off the live gap and
 *  width, so the slice always lines up with the rows CSS will lay out.
 *
 *  The mounted slice is React STATE: a scroll that moves it sets state,
 *  and measurement reads the slice the DOM actually reflects (the one
 *  last rendered), never a newer one still waiting to render. Call this
 *  from the component that renders the grid and nothing else (see
 *  WindowedGrid): the slice moves on every scrolled row, and whatever
 *  component owns it re-renders that often.
 *
 *  `enabled` false = no windowing (everything renders, no padding). Used
 *  while the ref points at a different kind of list than a card grid.
 *  `frozen` holds the current slice (drags: the active card must stay
 *  mounted). `resetKey` forgets measured heights (cover size, column
 *  count, navigation — anything that changes what a row is). */
export interface GridWindow {
  /** Item indices to render: [start, end). */
  start: number;
  end: number;
  columns: number;
  /** The height of the rows above / below the mounted ones. For reading;
   *  to lay it out, use `padStyle`. */
  padTop: number;
  padBottom: number;
  /** Put this on the grid element, with the class `window-pad`: it sizes
   *  the two spacers (the element's ::before and ::after) that stand in
   *  for the rows that aren't mounted.
   *
   *  NOT padding on the grid (it was, until 2026-12-22). When the space
   *  above grows or shrinks for a reason that isn't the scroll — the
   *  estimate for unmeasured rows moved, a row turned out taller than its
   *  estimate — the browser's scroll anchoring is what keeps the cards
   *  still on screen, and the engine switches anchoring OFF for a layout
   *  in which padding changed on any element between the anchor and the
   *  scroller. With padding, every such change was a visible lurch: 15 to
   *  90px on nearly every scrolled row after a monitor hop, which re-flows
   *  the grid and so forgets every measured height. A spacer beside the
   *  cards is not on that path; anchoring holds (checked in the engine
   *  with a test page: padding jumps, a spacer doesn't). */
  padStyle: CSSProperties;
  /** Scroll the container so the row holding `index` sits `delta` px below
   *  the container's top edge. Callers fine-tune against the real element
   *  once it has rendered (estimated rows above make this approximate). */
  scrollToIndex: (index: number, delta?: number) => void;
}

interface RowRange {
  start: number;
  end: number;
}

function scrollParentOf(el: HTMLElement | null): HTMLElement | null {
  let node = el?.parentElement ?? null;
  while (node) {
    const oy = getComputedStyle(node).overflowY;
    if (oy === "auto" || oy === "scroll") return node;
    node = node.parentElement;
  }
  return null;
}

export function useGridWindow({
  scrollRef,
  gridRef,
  count,
  minColumnWidth,
  estimateRowHeight,
  overscan = 2,
  resetKey,
  enabled = true,
  frozen = false,
}: {
  /** The scroller. Omitted = the nearest scrolling ancestor of the grid,
   *  found on mount (lists deep in a page needn't thread the ref down). */
  scrollRef?: RefObject<HTMLElement | null>;
  gridRef: RefObject<HTMLElement | null>;
  count: number;
  /** The auto-fill column minimum. Omitted = a single-column list of
   *  variable-height rows (each child is a row). */
  minColumnWidth?: number;
  estimateRowHeight: number;
  overscan?: number;
  resetKey: string;
  enabled?: boolean;
  frozen?: boolean;
}): GridWindow {
  const foundScrollRef = useRef<HTMLElement | null>(null);
  const scrollEl = () => (scrollRef ? scrollRef.current : foundScrollRef.current);

  // The slice (rows) and the layout facts it was computed from. State so a
  // change always renders; refs only cache measurements.
  const [range, setRange] = useState<RowRange>({ start: 0, end: 0 });
  const [, setVersion] = useState(0);
  // The slice the DOM reflects — what `range` was on the last render.
  const renderedRangeRef = useRef(range);
  renderedRangeRef.current = range;

  const heightsRef = useRef<number[]>([]);
  // What the last render laid out above the mounted rows — so a
  // measurement-only re-render happens only when that would change.
  // `measuredAbove` is the part of that padding made of MEASURED rows; the
  // rest is estimate, and estimate drift is never a reason to re-render.
  const lastPadRef = useRef<{ padTop: number; startRow: number; measuredAbove: number } | null>(null);
  // The estimate for rows never measured: the MEDIAN of measured rows. It
  // was the mean until 2026-12-22, when a recording showed one album with a
  // very tall cover (a 996px row among 288px ones) moving the mean by 50px
  // and with it every unmeasured row: the page grew ten thousand pixels in
  // one frame. Most rows of a grid are one height; the median is that
  // height and an odd row can't move it. Counted in quarter-pixel buckets.
  const fallbackRef = useRef(estimateRowHeight);
  const heightCountsRef = useRef<Map<number, number>>(new Map());
  const measuredCountRef = useRef(0);
  const columnsRef = useRef(1);
  const gapRef = useRef(0);
  const gridWidthRef = useRef(-1);
  // What sits at the top of the viewport: the first item of the top row and
  // where that row's top is against the viewport's (≤ 0 when it is cut
  // off), with the scroll offset it was read at. Read from the mounted
  // cards at every settle, BEFORE anything re-flows, so a column change
  // knows what to put back; held as it is while the offset hasn't moved, so
  // a window that re-flows several times in a row (a monitor hop does,
  // twice each way) returns to the same item, not to a neighbour.
  const anchorRef = useRef<{ item: number; delta: number; scrollTop: number } | null>(null);
  // Set by a column re-flow: once the new rows have rendered, put the
  // anchor item exactly where it was (the scroll offset the re-flow chose
  // came from estimated heights).
  const alignRef = useRef<{ item: number; delta: number; tries: number } | null>(null);
  const lastResetRef = useRef(resetKey);
  const forgetMeasured = () => {
    heightsRef.current = [];
    heightCountsRef.current = new Map();
    measuredCountRef.current = 0;
  };
  const forgetHeights = () => {
    forgetMeasured();
    fallbackRef.current = estimateRowHeight;
    // Different rows, possibly different items: nothing to return to.
    anchorRef.current = null;
    alignRef.current = null;
  };
  const bucketOf = (h: number) => Math.round(h * 4) / 4;
  const countHeight = (h: number, by: 1 | -1) => {
    const counts = heightCountsRef.current;
    const k = bucketOf(h);
    const n = (counts.get(k) ?? 0) + by;
    if (n > 0) counts.set(k, n);
    else counts.delete(k);
  };
  /** Re-price the unmeasured rows at the median measured height. */
  const reprice = () => {
    const n = measuredCountRef.current;
    if (n === 0) return;
    const counts = heightCountsRef.current;
    const keys = Array.from(counts.keys()).sort((a, b) => a - b);
    let seen = 0;
    for (const k of keys) {
      seen += counts.get(k)!;
      if (seen * 2 >= n) {
        fallbackRef.current = k;
        return;
      }
    }
  };
  if (lastResetRef.current !== resetKey) {
    lastResetRef.current = resetKey;
    forgetHeights();
  }

  // Read live (not captured): the layout effect may have just changed the
  // column count in the same pass.
  const rowsNow = () => (enabled ? Math.ceil(count / Math.max(1, columnsRef.current)) : 0);
  const rowHeight = (r: number) => heightsRef.current[r] ?? fallbackRef.current;
  // The grid's top edge in the scroller's content coordinates — where row 0
  // begins (the padding sits inside the grid box, so its border top is the
  // origin whatever the padding is). For scrollToIndex only.
  const gridTop = () => {
    const sc = scrollEl();
    const grid = gridRef.current;
    if (!sc || !grid) return 0;
    return grid.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop;
  };
  /** The part of the grid on screen, in grid coordinates (row 0 = 0):
   *  from bounding rects against the window, clipped to the scroller's box
   *  when one is known. Nothing here reads scrollTop, so it's right
   *  whichever element actually scrolls — the guessed scroll parent, an
   *  ancestor of it, or the document. */
  const visibleSpan = (): { top: number; bottom: number } | null => {
    const grid = gridRef.current;
    if (!grid) return null;
    const gridRect = grid.getBoundingClientRect();
    const sc = scrollEl();
    let clipTop = 0;
    let clipBottom = window.innerHeight;
    if (sc) {
      const r = sc.getBoundingClientRect();
      clipTop = Math.max(clipTop, r.top);
      clipBottom = Math.min(clipBottom, r.bottom);
    }
    return { top: clipTop - gridRect.top, bottom: clipBottom - gridRect.top };
  };

  /** The slice the scroll position calls for, or null when the current one
   *  still serves. The slice moves as soon as a row crosses either edge of
   *  the viewport, so each move mounts one row and unmounts one: the work
   *  arrives in the smallest pieces, and a main-thread-driven scroll
   *  (middle-click autoscroll) never has a big mount to wait behind. */
  const nextRange = (cur: RowRange): RowRange | null => {
    const rows = rowsNow();
    const span = visibleSpan();
    if (!span || rows === 0) return cur.start === 0 && cur.end === 0 ? null : { start: 0, end: 0 };
    const viewTop = span.top;
    const viewBottom = span.bottom;
    const gap = gapRef.current;
    let y = 0;
    let visStart = -1;
    let visEnd = rows;
    for (let r = 0; r < rows; r++) {
      const h = rowHeight(r);
      if (visStart < 0 && y + h > viewTop) visStart = r;
      if (y > viewBottom) {
        visEnd = r;
        break;
      }
      y += h + gap;
    }
    if (visStart < 0) visStart = Math.max(0, rows - 1);
    const slack = Math.max(1, overscan);
    const serves =
      cur.end <= rows &&
      visStart >= cur.start &&
      visEnd <= cur.end &&
      (visStart - cur.start >= slack || cur.start === 0) &&
      (cur.end - visEnd >= slack || cur.end === rows);
    if (serves) return null;
    const start = Math.max(0, visStart - overscan);
    const end = Math.min(rows, Math.max(visEnd + overscan, start + 1));
    if (start === cur.start && end === cur.end) return null;
    return { start, end };
  };

  // Set by a column re-flow: the next settle must re-slice whatever the
  // current slice seems to serve, because the rows it was built on are gone.
  const forceRangeRef = useRef(false);

  /** The column count changed under a populated grid (a window resize, a
   *  monitor hop, the header zoom): keep the SAME ITEMS in view. Before this
   *  (2026-10-04, the probe logs) the change only forgot every row height;
   *  the slice stayed as it was until the next scroll, whose first settle
   *  then re-sliced from a cold estimate, landed on different rows, and
   *  remounted the whole window — 100+ card mounts and a 40ms+ frame on
   *  the first scroll after a zoom, with the content jumping under the
   *  pointer. Now the item at the top of the viewport is put back where it
   *  was: the heights are dropped (rows hold different items now) but the
   *  estimate survives (card height doesn't depend on the column count:
   *  cards are fixed-width), the scroll offset is moved so that item's row
   *  sits where it was, and the slice is rebuilt at once. Most of the
   *  mounted cards stay mounted — they're the same items.
   *
   *  The item comes from `anchorRef`, read off the mounted cards at the
   *  last settle (2026-12-22). It used to be worked out here, from the row
   *  heights — but a monitor hop re-flows TWICE in a row (the window is
   *  resized for the new scale a frame before the page learns the scale:
   *  5 columns → 4 → 5), the second time with no row measured yet, so
   *  nothing was anchored and the page stayed at an offset computed for
   *  the wrong column count: about a hundred albums away, per hop. The
   *  anchor is the same through any number of re-flows, and once the new
   *  rows have rendered the item is nudged onto its exact old spot
   *  (alignAnchor): the offset chosen here is from estimated heights. */
  const reflowColumns = (newColumns: number) => {
    const oldColumns = Math.max(1, columnsRef.current);
    const held = anchorRef.current;
    // Drop the per-row heights (rows re-flow), keep the estimate.
    forgetMeasured();
    columnsRef.current = newColumns;
    const sc = scrollEl();
    const topBefore = sc?.scrollTop;
    if (held && sc && count > 0) {
      const item = Math.min(held.item, count - 1);
      scrollToIndex(item, held.delta);
      // Still the anchor: the offset it is held against is the new one.
      anchorRef.current = { item, delta: held.delta, scrollTop: sc.scrollTop };
      alignRef.current = { item, delta: held.delta, tries: 0 };
    }
    if (probe.on) {
      probe.ev("reflow", {
        oldColumns,
        newColumns,
        anchor: held,
        estimate: fallbackRef.current,
        rendered: renderedRangeRef.current,
        gridWidth: gridRef.current?.clientWidth,
        topBefore,
        topAfter: sc?.scrollTop,
      });
    }
    // ALWAYS re-slice, anchored or not (2026-10-17). The render that just
    // committed picked its items with the OLD column count, and CSS has
    // already flowed them into the new columns: the DOM holds a different
    // number of rows than the arithmetic assumes. Left alone, the "still
    // serves" test below answers from that arithmetic, passes, and nothing
    // re-renders — the viewport sits in blank padding under a too-short
    // slice until a scroll forces a rebuild. The cover-size slider hit
    // this on every tick that changed the column count (the size reset
    // forgets the anchor first, so the anchored path above never runs).
    forceRangeRef.current = true;
  };

  /** Note what is at the top of the viewport (see `anchorRef`), from the
   *  mounted cards where they reach it — exact, whatever the estimates
   *  say — and from the row arithmetic where they don't (a far jump that
   *  hasn't rendered yet). */
  const captureAnchor = () => {
    const sc = scrollEl();
    const grid = gridRef.current;
    const span = visibleSpan();
    if (!sc || !grid || !span || count === 0) return;
    // The grid is a width its columns weren't counted for: it has re-flowed
    // and the re-flow pass hasn't run yet. The cards are not in the rows
    // the arithmetic thinks; what was noted before still stands.
    if (gridWidthRef.current >= 0 && grid.clientWidth !== gridWidthRef.current) return;
    const held = anchorRef.current;
    const scrollTop = sc.scrollTop;
    if (held && Math.abs(scrollTop - held.scrollTop) < 1) return;
    // Scrolled since a re-flow chose its spot: the user has taken over.
    alignRef.current = null;
    const columns = Math.max(1, columnsRef.current);
    const { start, end } = renderedRangeRef.current;
    const viewTop = grid.getBoundingClientRect().top + span.top;
    let row = -1;
    let delta = 0;
    for (let r = start; r < end; r++) {
      const child = grid.children[(r - start) * columns];
      if (!child) break;
      const rect = child.getBoundingClientRect();
      if (rect.bottom > viewTop) {
        // Only when the mounted rows start at or above the viewport's top:
        // otherwise the viewport is over rows that aren't mounted.
        if (r === 0 || r > start || rect.top <= viewTop) {
          row = r;
          delta = rect.top - viewTop;
        }
        break;
      }
    }
    if (row < 0) {
      const rows = rowsNow();
      const gap = gapRef.current;
      let y = 0;
      row = Math.max(0, rows - 1);
      for (let r = 0; r < rows; r++) {
        const h = rowHeight(r);
        if (y + h > span.top) {
          row = r;
          break;
        }
        y += h + gap;
      }
      delta = y - span.top;
    }
    // The same item for as long as its row is the one at the top: the
    // first item of the row would do, but a re-flow there and back would
    // then land a row early.
    const item = held && Math.floor(held.item / columns) === row ? held.item : row * columns;
    anchorRef.current = { item, delta, scrollTop };
  };

  /** After a re-flow's new rows have rendered: move the scroll offset so
   *  the anchor item's row sits exactly where it did. Before paint (this
   *  runs in the layout effect's settle), so nothing is seen to move. */
  const alignAnchor = () => {
    const want = alignRef.current;
    if (!want) return;
    const sc = scrollEl();
    const grid = gridRef.current;
    const span = visibleSpan();
    if (!sc || !grid || !span) {
      alignRef.current = null;
      return;
    }
    const columns = Math.max(1, columnsRef.current);
    const { start, end } = renderedRangeRef.current;
    const row = Math.floor(want.item / columns);
    const child = row >= start && row < end ? grid.children[(row - start) * columns] : undefined;
    if (!child) {
      // Not rendered yet: the next pass, a few times at most.
      if (++want.tries > 4) alignRef.current = null;
      return;
    }
    const viewTop = grid.getBoundingClientRect().top + span.top;
    const off = child.getBoundingClientRect().top - viewTop - want.delta;
    if (Math.abs(off) >= 0.5) sc.scrollTop += off;
    alignRef.current = null;
    anchorRef.current = { item: want.item, delta: want.delta, scrollTop: sc.scrollTop };
    if (probe.on) probe.ev("align", { item: want.item, off, scrollTop: sc.scrollTop });
  };

  /** Read the live column count + gap off the grid; true when either changed. */
  const measureColumns = (): boolean => {
    const grid = gridRef.current;
    if (!grid) return false;
    const cs = getComputedStyle(grid);
    const gap = parseFloat(cs.rowGap) || 0;
    const colGap = parseFloat(cs.columnGap) || 0;
    const width = grid.clientWidth;
    const columns =
      minColumnWidth == null
        ? 1
        : width > 0
          ? Math.max(1, Math.floor((width + colGap) / (minColumnWidth + colGap)))
          : columnsRef.current;
    const changed = columns !== columnsRef.current || gap !== gapRef.current;
    gapRef.current = gap;
    gridWidthRef.current = width;
    if (columns !== columnsRef.current) reflowColumns(columns);
    return changed;
  };

  /** Row heights from the rendered rows (the slice the DOM reflects); true
   *  when any changed. Fractional (the rect, not offsetHeight): rows lay
   *  out at fractions, and rounding each row turned into padding shifted
   *  the content by a pixel or two per slice move. Card roots carry no
   *  transform, so the rect is the layout height.
   *
   *  A change counts only past ONE CSS pixel (2026-10-04). At a fractional
   *  device pixel ratio (the header zoom, a monitor hop) the browser snaps
   *  layout to device pixels, so the same row measures a fraction
   *  differently at different scroll offsets; the old 0.05px threshold took
   *  that noise for real changes, and every scrolled frame re-rendered the
   *  whole grid for its "new" measurements — a 25–35ms frame per slice move,
   *  a jump under middle-click autoscroll. A row measured once stays
   *  measured; a real change (a cover decoding at another aspect) is
   *  always more than a pixel. */
  const measureRows = (): boolean => {
    const grid = gridRef.current;
    if (!grid) return false;
    const { start, end } = renderedRangeRef.current;
    const columns = columnsRef.current;
    const children = grid.children;
    let changed = false;
    for (let r = start; r < end; r++) {
      const child = children[(r - start) * columns] as HTMLElement | undefined;
      if (!child) break;
      const h = child.getBoundingClientRect().height;
      const had = heightsRef.current[r];
      // Probe: every difference from the recorded height, counted or not.
      if (probe.on && h > 0 && (had == null || had !== h)) probe.ev("rowh", { r, had: had ?? null, h });
      if (h > 0 && (had == null || Math.abs(had - h) >= 1)) {
        heightsRef.current[r] = h;
        if (had == null) measuredCountRef.current++;
        else countHeight(had, -1);
        countHeight(h, 1);
        changed = true;
      }
    }
    if (changed) reprice();
    return changed;
  };

  /** Would the padding above the mounted rows differ from what the last
   *  render laid out, for a MEASURED row? Only then does a measurement-only
   *  re-render show anything. The estimated part of that padding (rows
   *  never mounted, priced at the estimate) can drift as rows are measured
   *  below the viewport; after a far jump a hundred estimated rows sat
   *  above, and each nudge of the estimate crossed any pixel threshold —
   *  two grid renders per slice move for seconds (2026-10-04, the probe
   *  log). The next slice render carries the drift, and the browser's
   *  scroll anchoring keeps the content still when it lands — which it
   *  only does because the space above is a spacer and not padding on the
   *  grid (see `padStyle`). Stale past one pixel: below that is
   *  device-pixel snapping noise. */
  const paddingAboveStale = (): boolean => {
    const last = lastPadRef.current;
    if (!last) return true;
    let measuredAbove = 0;
    for (let r = 0; r < last.startRow; r++) measuredAbove += heightsRef.current[r] ?? 0;
    return Math.abs(measuredAbove - last.measuredAbove) >= 1;
  };

  /** One settle pass: measure, then move the slice if the scroll position
   *  calls for it (or re-render for new measurements alone, when they
   *  change the padding above). Shared by the layout effect and the DOM
   *  listeners. */
  const settle = (opts: { measure: boolean; transition?: boolean }) => {
    if (!enabled) return;
    const probeT0 = probe.on ? performance.now() : 0;
    let remeasured = false;
    if (opts.measure) {
      const a = measureColumns();
      // After a re-flow the DOM's rows are the OLD column layout; their
      // heights belong to no row of the new one, so they aren't recorded
      // this pass — the re-slice below renders the new rows, and the next
      // pass measures those.
      const b = forceRangeRef.current ? false : measureRows();
      remeasured = a || b;
      // The rows a re-flow asked for are in: put its anchor item back.
      if (!forceRangeRef.current) alignAnchor();
    }
    // What is at the top of the viewport now — unless a re-flow is waiting
    // for its rows, when the mounted cards are still in the old ones.
    if (!forceRangeRef.current) captureAnchor();
    // After a column re-flow the rendered slice is in the OLD rows: treat it
    // as serving nothing so the new one is built now, not on the next scroll.
    // A frozen grid (a drag in progress) keeps the flag for its next settle.
    const forced = !frozen && forceRangeRef.current;
    if (!frozen) forceRangeRef.current = false;
    const next = frozen
      ? null
      : nextRange(forced ? { start: 0, end: 0 } : renderedRangeRef.current) ??
        (forced ? { start: 0, end: 0 } : null);
    if (next) {
      // A scroll-driven move renders as a transition: React time-slices
      // the row mount in ~5ms pieces and yields between them, so a 165Hz
      // display keeps painting instead of dropping a frame per row (the
      // dev build's row mount is ~9ms, a 6ms frame). The overscan rows
      // cover the frame or two the slice now takes to land. The layout
      // effect's own settle (mount, resize) stays synchronous: its first
      // slice must paint with the grid.
      if (opts.transition) startTransition(() => setRange(next));
      else setRange(next);
      if (probe.on) {
        probe.ev("slice", {
          from: renderedRangeRef.current,
          to: next,
          transition: !!opts.transition,
          forced,
          ms: performance.now() - probeT0,
        });
      }
    } else if (remeasured && paddingAboveStale()) {
      setVersion((v) => v + 1);
      if (probe.on) probe.ev("remeasure-render", { ms: performance.now() - probeT0 });
    } else if (probe.on) {
      const ms = performance.now() - probeT0;
      if (ms > 1) probe.ev("settle-slow", { measure: opts.measure, ms });
    }
  };

  // Keep the latest closure reachable from the DOM listeners without re-binding.
  const settleRef = useRef(settle);
  settleRef.current = settle;

  // After every render: measure what's mounted and settle the slice before
  // paint. Each pass only sets state when something moved, so it converges
  // in a pass or two; a pathological layout (a scrollbar flipping the column
  // count with every padding change) is capped per frame.
  const passesRef = useRef(0);
  useLayoutEffect(() => {
    if (!enabled) {
      if (range.start !== 0 || range.end !== 0) setRange({ start: 0, end: 0 });
      return;
    }
    if (!scrollRef) foundScrollRef.current = scrollParentOf(gridRef.current);
    if (passesRef.current++ === 0) requestAnimationFrame(() => (passesRef.current = 0));
    if (probe.on) {
      probe.ev("commit", {
        range,
        columns: columnsRef.current,
        pad: lastPadRef.current?.padTop,
        children: gridRef.current?.childElementCount,
        pass: passesRef.current,
      });
    }
    if (passesRef.current > 8) return;
    settle({ measure: true });
  });

  // Listeners. Scroll is heard at the document, capturing — scroll events
  // don't bubble, but capture sees every element's, so it doesn't matter
  // which ancestor is the one that scrolls. Resize watches the grid (its
  // width sets the columns, its height moves with the padding) and the
  // scroller's box when one is known. Re-bound when the ref lands on a
  // new element.
  const boundRef = useRef<{ sc: HTMLElement | null; grid: HTMLElement; off: () => void } | null>(null);
  useLayoutEffect(() => {
    if (!scrollRef) foundScrollRef.current = scrollParentOf(gridRef.current);
    const sc = scrollEl();
    const grid = gridRef.current;
    if (!enabled || !grid) {
      boundRef.current?.off();
      boundRef.current = null;
      return;
    }
    if (boundRef.current && boundRef.current.sc === sc && boundRef.current.grid === grid) return;
    boundRef.current?.off();
    // Scroll events outrun frames (wheel bursts, scrollbar drags); one
    // settle per frame is all a frame can show.
    let scrollFrame: number | null = null;
    const onScroll = () => {
      if (scrollFrame != null) return;
      scrollFrame = requestAnimationFrame(() => {
        scrollFrame = null;
        settleRef.current({ measure: false, transition: true });
      });
    };
    const ro = new ResizeObserver(() => {
      if (probe.on) {
        probe.ev("grid-resize", {
          gridWidth: grid.clientWidth,
          gridHeight: grid.clientHeight,
          scrollerHeight: sc?.clientHeight,
          dpr: window.devicePixelRatio,
        });
      }
      settleRef.current({ measure: true });
    });
    document.addEventListener("scroll", onScroll, { capture: true, passive: true });
    if (sc) ro.observe(sc);
    ro.observe(grid);
    boundRef.current = {
      sc,
      grid,
      off: () => {
        document.removeEventListener("scroll", onScroll, { capture: true });
        if (scrollFrame != null) cancelAnimationFrame(scrollFrame);
        ro.disconnect();
      },
    };
  });
  // Unmount: unbind AND forget the binding — StrictMode (dev) runs this
  // teardown and then the effects again on mount, and a binding left on
  // record would make the rebind pass skip itself: a grid with no scroll
  // listener at all.
  useLayoutEffect(
    () => () => {
      boundRef.current?.off();
      boundRef.current = null;
    },
    [],
  );

  const scrollToIndex = useCallback(
    (index: number, delta = 0) => {
      const sc = scrollEl();
      if (!sc) return;
      const columns = Math.max(1, columnsRef.current);
      const row = Math.max(0, Math.floor(index / columns));
      let y = 0;
      for (let i = 0; i < row; i++) y += (heightsRef.current[i] ?? fallbackRef.current) + gapRef.current;
      sc.scrollTop = gridTop() + y - delta;
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [scrollRef, gridRef],
  );

  if (!enabled) {
    return {
      start: 0,
      end: count,
      columns: columnsRef.current,
      padTop: 0,
      padBottom: 0,
      padStyle: padStyleOf(0, 0, 0),
      scrollToIndex,
    };
  }
  const columns = Math.max(1, columnsRef.current);
  const rows = rowsNow();
  const startRow = Math.min(range.start, rows);
  const endRow = Math.min(range.end, rows);
  const gap = gapRef.current;
  let padTop = 0;
  let measuredAbove = 0;
  for (let r = 0; r < startRow; r++) {
    const measured = heightsRef.current[r];
    if (measured != null) measuredAbove += measured;
    padTop += (measured ?? fallbackRef.current) + gap;
  }
  let padBottom = 0;
  for (let r = endRow; r < rows; r++) padBottom += gap + rowHeight(r);
  lastPadRef.current = { padTop, startRow, measuredAbove };
  return {
    start: Math.min(count, startRow * columns),
    end: Math.min(count, endRow * columns),
    columns,
    padTop,
    padBottom,
    padStyle: padStyleOf(padTop, padBottom, gap),
    scrollToIndex,
  };
}

/** The spacers' sizes as the custom properties `.window-pad` reads
 *  (App.css). In a grid or a flex column the container's own gap sits
 *  between a spacer and the rows, so it comes off the spacer; a spacer with
 *  nothing to stand in for isn't drawn at all (it would still cost a gap). */
function padStyleOf(padTop: number, padBottom: number, gap: number): CSSProperties {
  return {
    "--window-pad-top": `${Math.max(0, padTop - gap)}px`,
    "--window-pad-top-display": padTop > 0 ? "block" : "none",
    "--window-pad-bottom": `${Math.max(0, padBottom - gap)}px`,
    "--window-pad-bottom-display": padBottom > 0 ? "block" : "none",
  } as CSSProperties;
}
