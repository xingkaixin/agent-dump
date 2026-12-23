type ScrollAxis = "x" | "y";
type ScrollAxes = "x" | "y" | "both";
type ScrollMode = "always" | "overlay";

interface BarRefs {
  bar: HTMLDivElement;
  thumb: HTMLDivElement;
  fadeTimer: number;
}

interface AxisMetrics {
  maxScroll: number;
  maxPos: number;
}

const MIN_THUMB_PX = 32;
const MAX_THUMB_RATIO = 0.4;
const OVERLAY_FADE_MS = 800;

let cachedMode: ScrollMode | null = null;
const activeRoots = new Set<HTMLElement>();

const detectSystemScrollbarMode = (): ScrollMode => {
  const probe = document.createElement("div");
  probe.style.cssText =
    "position:fixed;top:-9999px;left:-9999px;width:100px;height:100px;overflow:scroll;visibility:hidden;pointer-events:none;";
  document.body.appendChild(probe);
  const gutter = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  return gutter > 0 ? "always" : "overlay";
};

const syncAllModes = () => {
  const next = detectSystemScrollbarMode();
  if (next === cachedMode) return;
  cachedMode = next;
  for (const root of activeRoots) {
    root.dataset.sbMode = next;
  }
};

const isTouchOnly = (): boolean =>
  window.matchMedia("(hover: none) and (pointer: coarse)").matches;

const prefersReducedMotion = (): boolean =>
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

const mountOne = (root: HTMLElement) => {
  if (root.dataset.saMounted === "1") return;
  const viewport = root.querySelector<HTMLElement>(".sa-viewport");
  if (!viewport) return;
  root.dataset.saMounted = "1";

  const axes = (root.dataset.scrollAxes as ScrollAxes | undefined) ?? "both";
  const useX = axes === "x" || axes === "both";
  const useY = axes === "y" || axes === "both";
  const touchOnly = isTouchOnly();

  if (cachedMode === null) {
    cachedMode = detectSystemScrollbarMode();
  }
  root.dataset.sbMode = cachedMode;
  activeRoots.add(root);

  const makeBar = (axis: ScrollAxis): BarRefs => {
    const bar = document.createElement("div");
    bar.className = `sa-bar sa-bar-${axis}`;
    bar.setAttribute("aria-hidden", "true");
    const track = document.createElement("div");
    track.className = "sa-track";
    const thumb = document.createElement("div");
    thumb.className = "sa-thumb";
    bar.append(track, thumb);
    root.append(bar);
    return { bar, thumb, fadeTimer: 0 };
  };

  const barY = !touchOnly && useY ? makeBar("y") : null;
  const barX = !touchOnly && useX ? makeBar("x") : null;
  const metrics: Record<ScrollAxis, AxisMetrics> = {
    x: { maxScroll: 0, maxPos: 0 },
    y: { maxScroll: 0, maxPos: 0 },
  };

  const syncAxis = (axis: ScrollAxis, ui: BarRefs | null) => {
    const isY = axis === "y";
    const client = isY ? viewport.clientHeight : viewport.clientWidth;
    const scroll = isY ? viewport.scrollHeight : viewport.scrollWidth;
    const pos = isY ? viewport.scrollTop : viewport.scrollLeft;
    const overflow = client > 0 && scroll - client > 1.5;

    root.dataset[isY ? "hasY" : "hasX"] = overflow ? "1" : "0";
    ui?.bar.classList.toggle("has-overflow", overflow);

    if (!overflow) {
      metrics[axis].maxScroll = 0;
      metrics[axis].maxPos = 0;
      if (isY) {
        root.dataset.canTop = "0";
        root.dataset.canBottom = "0";
      } else {
        root.dataset.canLeft = "0";
        root.dataset.canRight = "0";
      }
      return;
    }

    const maxScroll = Math.max(1, scroll - client);
    if (isY) {
      root.dataset.canTop = pos > 2 ? "1" : "0";
      root.dataset.canBottom = pos < maxScroll - 2 ? "1" : "0";
    } else {
      root.dataset.canLeft = pos > 2 ? "1" : "0";
      root.dataset.canRight = pos < maxScroll - 2 ? "1" : "0";
    }

    if (!ui) return;
    const trackLen = isY ? ui.bar.clientHeight : ui.bar.clientWidth;
    if (trackLen <= 0) return;

    const rawThumb = (client / scroll) * trackLen;
    const maxThumb = Math.max(MIN_THUMB_PX, Math.floor(trackLen * MAX_THUMB_RATIO));
    const thumbLen = Math.max(MIN_THUMB_PX, Math.min(maxThumb, Math.round(rawThumb)));
    const maxPos = Math.max(0, trackLen - thumbLen);
    const ratio = Math.max(0, Math.min(1, pos / maxScroll));
    const offset = Math.round(ratio * maxPos);

    metrics[axis].maxScroll = maxScroll;
    metrics[axis].maxPos = maxPos;

    if (isY) {
      ui.thumb.style.height = `${thumbLen}px`;
      ui.thumb.style.transform = `translateY(${offset}px)`;
    } else {
      ui.thumb.style.width = `${thumbLen}px`;
      ui.thumb.style.transform = `translateX(${offset}px)`;
    }
  };

  let rafId = 0;
  const update = () => {
    rafId = 0;
    if (useY) syncAxis("y", barY);
    if (useX) syncAxis("x", barX);
    // Re-sync once when both axes exist so corner clearance reflects updated hasX/hasY flags.
    if (barY && barX) {
      syncAxis("y", barY);
      syncAxis("x", barX);
    }
  };

  const scheduleUpdate = () => {
    if (!rafId) rafId = window.requestAnimationFrame(update);
  };

  const wake = (ui: BarRefs | null) => {
    if (!ui || !ui.bar.classList.contains("has-overflow")) return;
    ui.bar.classList.add("is-scrolling");
    window.clearTimeout(ui.fadeTimer);
    ui.fadeTimer = window.setTimeout(() => {
      ui.bar.classList.remove("is-scrolling");
    }, OVERLAY_FADE_MS);
  };

  viewport.addEventListener(
    "scroll",
    () => {
      update();
      wake(barY);
      wake(barX);
    },
    { passive: true },
  );

  const bindBar = (axis: ScrollAxis, ui: BarRefs | null) => {
    if (!ui) return;
    const isY = axis === "y";

    ui.bar.addEventListener("pointerenter", () => ui.bar.classList.add("is-hovered"));
    ui.bar.addEventListener("pointerleave", () => ui.bar.classList.remove("is-hovered"));

    ui.bar.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      event.preventDefault();
      event.stopPropagation();

      const { maxScroll, maxPos } = metrics[axis];
      if (maxScroll <= 0 || maxPos <= 0) return;

      if (event.target !== ui.thumb) {
        const rect = ui.thumb.getBoundingClientRect();
        const clickCoord = isY ? event.clientY : event.clientX;
        const thumbStart = isY ? rect.top : rect.left;
        const dir = clickCoord < thumbStart ? -1 : 1;
        const page = (isY ? viewport.clientHeight : viewport.clientWidth) * 0.85;
        const behavior: ScrollBehavior = prefersReducedMotion() ? "auto" : "smooth";
        if (isY) viewport.scrollBy({ top: dir * page, behavior });
        else viewport.scrollBy({ left: dir * page, behavior });
        return;
      }

      ui.bar.classList.add("is-dragging");
      try {
        ui.bar.setPointerCapture(event.pointerId);
      } catch {
        /* ignore synthetic pointer events without active pointerId */
      }

      const startCoord = isY ? event.clientY : event.clientX;
      const startScroll = isY ? viewport.scrollTop : viewport.scrollLeft;

      const onMove = (ev: PointerEvent) => {
        const delta = (isY ? ev.clientY : ev.clientX) - startCoord;
        const nextScroll = startScroll + (delta / maxPos) * maxScroll;
        if (isY) viewport.scrollTop = nextScroll;
        else viewport.scrollLeft = nextScroll;
      };

      const onUp = (ev: PointerEvent) => {
        ui.bar.classList.remove("is-dragging");
        try {
          ui.bar.releasePointerCapture(ev.pointerId);
        } catch {
          /* already released */
        }
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onUp);
        wake(ui);
      };

      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onUp);
    });
  };

  bindBar("y", barY);
  bindBar("x", barX);

  if ("ResizeObserver" in window) {
    const ro = new ResizeObserver(scheduleUpdate);
    ro.observe(viewport);
    if (viewport.firstElementChild) ro.observe(viewport.firstElementChild);
  }
  if ("MutationObserver" in window) {
    const mo = new MutationObserver(scheduleUpdate);
    mo.observe(viewport, { childList: true, characterData: true, subtree: true });
  }
  scheduleUpdate();
};

let globalListenersBound = false;

export const initScrollAreas = () => {
  const roots = document.querySelectorAll<HTMLElement>("[data-scroll-area]");
  if (!roots.length) return;
  for (const root of roots) {
    mountOne(root);
  }
  if (!globalListenersBound) {
    globalListenersBound = true;
    // Re-probe scrollbar mode on focus/resize so macOS users plugging in a mouse stay in sync.
    window.addEventListener("focus", syncAllModes, { passive: true });
    window.addEventListener("resize", syncAllModes, { passive: true });
  }
};
