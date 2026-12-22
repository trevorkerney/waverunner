/**
 * Publishes the real width of a vertical scrollbar's lane as the CSS variable
 * `--scrollbar-lane`.
 *
 * The engine decides that width (its scrollbar theme, the display scale), so
 * a stylesheet can't know it. A scroll box that keeps the lane reserved
 * (`.scrollbar-lane-4` in App.css) takes it out of its right padding, which
 * keeps its content lined up with whatever sits above and below the box.
 */
export function watchScrollbarLane() {
  const measure = () => {
    const probe = document.createElement("div");
    probe.style.cssText =
      "position:absolute;top:-9999px;left:0;width:100px;height:100px;overflow-y:scroll;visibility:hidden";
    const inner = document.createElement("div");
    probe.appendChild(inner);
    document.body.appendChild(probe);
    const lane = probe.getBoundingClientRect().width - inner.getBoundingClientRect().width;
    probe.remove();
    if (Number.isFinite(lane) && lane >= 0) {
      document.documentElement.style.setProperty("--scrollbar-lane", `${lane}px`);
    }
    // The lane is whole device pixels, so its CSS width shifts with the
    // display scale (the window dragged to another monitor, a zoom change).
    window
      .matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`)
      .addEventListener("change", measure, { once: true });
  };
  measure();
}
