/**
 * Dev-only scroll recorder, for chasing scroll stutter with numbers.
 *
 * F9 starts a recording, F9 again stops it (it stops itself after 90 s).
 * While it runs, every animation frame notes when the frame began, how late
 * the main thread got to it, where the scroller is, and where one card on
 * screen sits in the scroller's content — a card that moves in the content
 * while nothing but the scroll offset should be changing is a layout jump.
 * The grid window (useGridWindow) adds its own events: slice moves,
 * re-measures, column re-flows. On stop the lot is posted to a listener on
 * this machine (127.0.0.1) that writes it to a file; nothing leaves the PC.
 *
 * Not started in a production build (main.tsx), and `probe.on` is false
 * whenever nothing is recording, so the hooks cost one boolean read.
 */

const SINK = "http://127.0.0.1:47615/probe";
const MAX_MS = 90_000;

type ProbeEvent = [number, string, unknown?];

interface Recording {
  startedAt: number;
  metaStart: unknown;
  /** Per frame: frame start, main-thread lateness, scroll offset, tracked
   *  card's position in the content, which card that was. */
  t: number[];
  late: number[];
  top: number[];
  y: number[];
  tid: number[];
  events: ProbeEvent[];
  raf: number;
  stop: () => void;
}

let rec: Recording | null = null;
let badge: HTMLDivElement | null = null;

export const probe = {
  /** True while a recording runs. Check it before building an event. */
  on: false,
  ev(kind: string, data?: unknown) {
    if (rec) rec.events.push([performance.now(), kind, data]);
  },
};

function meta() {
  return {
    ua: navigator.userAgent,
    dpr: window.devicePixelRatio,
    inner: [window.innerWidth, window.innerHeight],
    screen: [window.screen.width, window.screen.height],
    screenPos: [window.screenX, window.screenY],
    appZoom: localStorage.getItem("app-zoom"),
    visibility: document.visibilityState,
  };
}

function showBadge(text: string, color: string) {
  if (!badge) {
    badge = document.createElement("div");
    badge.style.cssText =
      "position:fixed;left:8px;bottom:8px;z-index:99999;pointer-events:none;" +
      "font:600 11px/1 system-ui;padding:4px 6px;border-radius:4px;background:#000c;";
    document.body.appendChild(badge);
  }
  badge.textContent = text;
  badge.style.color = color;
}

function hideBadge() {
  badge?.remove();
  badge = null;
}

function start() {
  let scroller: HTMLElement | null = null;
  let tracked: HTMLElement | null = null;
  let trackedId = 0;
  let sincePick = 0;

  const pick = () => {
    if (!scroller) return;
    const r = scroller.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    const card = hit?.closest<HTMLElement>("[data-flip-id]") ?? null;
    if (card && scroller.contains(card)) {
      tracked = card;
      trackedId++;
      probe.ev("track", { id: trackedId, flipId: card.dataset.flipId });
    }
  };

  const onScroll = (e: Event) => {
    const target = e.target === document ? document.scrollingElement : e.target;
    if (target instanceof HTMLElement && target !== scroller) {
      scroller = target;
      tracked = null;
      probe.ev("scroller", { tag: target.tagName, cls: target.className.slice(0, 80) });
    }
  };
  const onWheel = (e: WheelEvent) => probe.ev("wheel", { dy: e.deltaY, ctrl: e.ctrlKey, mode: e.deltaMode });
  const onDown = (e: MouseEvent) => probe.ev("mousedown", { button: e.button });
  const onUp = (e: MouseEvent) => probe.ev("mouseup", { button: e.button });
  const onResize = () =>
    probe.ev("resize", { inner: [window.innerWidth, window.innerHeight], dpr: window.devicePixelRatio });
  const onVisibility = () => probe.ev("visibility", document.visibilityState);

  // The pixel ratio changes on a monitor hop and on a zoom; a media query
  // only reports leaving ONE ratio, so it is re-armed at each change.
  let dprQuery: MediaQueryList | null = null;
  const onDpr = () => {
    probe.ev("dpr", {
      dpr: window.devicePixelRatio,
      inner: [window.innerWidth, window.innerHeight],
      screenPos: [window.screenX, window.screenY],
    });
    armDpr();
  };
  const armDpr = () => {
    dprQuery?.removeEventListener("change", onDpr);
    dprQuery = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
    dprQuery.addEventListener("change", onDpr);
  };
  armDpr();

  const observers: PerformanceObserver[] = [];
  const observe = (type: string, read: (e: PerformanceEntry) => unknown) => {
    try {
      const po = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) probe.ev(type, read(e));
      });
      po.observe({ type });
      observers.push(po);
    } catch {
      // This engine doesn't report that entry type.
    }
  };
  observe("longtask", (e) => ({ start: e.startTime, ms: e.duration }));
  observe("long-animation-frame", (e) => {
    const f = e as PerformanceEntry & {
      blockingDuration?: number;
      renderStart?: number;
      styleAndLayoutStart?: number;
      scripts?: {
        invoker?: string;
        sourceFunctionName?: string;
        sourceURL?: string;
        duration: number;
        forcedStyleAndLayoutDuration?: number;
      }[];
    };
    return {
      start: f.startTime,
      ms: f.duration,
      blocking: f.blockingDuration,
      renderStart: f.renderStart,
      layoutStart: f.styleAndLayoutStart,
      scripts: (f.scripts ?? []).map((s) => ({
        invoker: s.invoker,
        fn: s.sourceFunctionName,
        url: s.sourceURL?.split("/").slice(-2).join("/"),
        ms: s.duration,
        forcedLayout: s.forcedStyleAndLayoutDuration,
      })),
    };
  });

  document.addEventListener("scroll", onScroll, { capture: true, passive: true });
  window.addEventListener("wheel", onWheel, { capture: true, passive: true });
  window.addEventListener("mousedown", onDown, true);
  window.addEventListener("mouseup", onUp, true);
  window.addEventListener("resize", onResize);
  document.addEventListener("visibilitychange", onVisibility);

  const r: Recording = {
    startedAt: performance.now(),
    metaStart: meta(),
    t: [],
    late: [],
    top: [],
    y: [],
    tid: [],
    events: [],
    raf: 0,
    stop: () => {
      cancelAnimationFrame(r.raf);
      dprQuery?.removeEventListener("change", onDpr);
      for (const po of observers) po.disconnect();
      document.removeEventListener("scroll", onScroll, { capture: true });
      window.removeEventListener("wheel", onWheel, { capture: true });
      window.removeEventListener("mousedown", onDown, true);
      window.removeEventListener("mouseup", onUp, true);
      window.removeEventListener("resize", onResize);
      document.removeEventListener("visibilitychange", onVisibility);
    },
  };

  const frame = (t: number) => {
    const now = performance.now();
    let top = -1;
    let y = NaN;
    if (scroller) {
      top = scroller.scrollTop;
      if (tracked && !tracked.isConnected) tracked = null;
      if (!tracked && sincePick++ > 10) {
        sincePick = 0;
        pick();
      }
      if (tracked) y = tracked.getBoundingClientRect().top + top;
    }
    r.t.push(t);
    r.late.push(now - t);
    r.top.push(top);
    r.y.push(y);
    r.tid.push(tracked ? trackedId : 0);
    if (now - r.startedAt > MAX_MS) {
      void stop();
      return;
    }
    r.raf = requestAnimationFrame(frame);
  };
  r.raf = requestAnimationFrame(frame);

  rec = r;
  probe.on = true;
  showBadge("● REC (F9 stops)", "#f55");
}

async function stop() {
  const r = rec;
  if (!r) return;
  r.stop();
  rec = null;
  probe.on = false;
  const body = JSON.stringify({
    metaStart: r.metaStart,
    metaEnd: meta(),
    startedAt: r.startedAt,
    t: r.t,
    late: r.late,
    top: r.top,
    y: r.y,
    tid: r.tid,
    events: r.events,
  });
  showBadge("saving…", "#fff");
  try {
    // text/plain keeps this a simple request: no preflight to the listener.
    await fetch(SINK, { method: "POST", body, headers: { "Content-Type": "text/plain" } });
    showBadge(`saved (${r.t.length} frames)`, "#5f5");
  } catch {
    showBadge("save FAILED: listener not running", "#f55");
    console.log("[scroll probe] could not reach the listener; recording kept at window.__scrollProbeLast");
    (window as unknown as { __scrollProbeLast: string }).__scrollProbeLast = body;
  }
  setTimeout(hideBadge, 2500);
}

export function installScrollProbe() {
  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "F9" || e.repeat) return;
      e.preventDefault();
      if (rec) void stop();
      else start();
    },
    true,
  );
}
