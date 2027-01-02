type ScrollAxis = "x" | "y";
type ScrollAxes = "x" | "y" | "both";
type ScrollMode = "always" | "overlay";

interface BarRefs {
  bar: HTMLDivElement;
  thumb: HTMLDivElement;
  fadeTimer: number;
  hasOverflow: boolean;
  isScrolling: boolean;
}

interface AxisMetrics {
  maxScroll: number;
  maxPos: number;
}

interface AxisSnapshot {
  client: number;
  scroll: number;
  pos: number;
  trackLen: number;
  overflow: boolean;
  maxScroll: number;
}

interface UpdateTask {
  read: () => void;
  write: () => boolean;
  readCorner: () => void;
  writeThumb: () => void;
}

const MIN_THUMB_PX = 32;
const MAX_THUMB_RATIO = 0.4;
const OVERLAY_FADE_MS = 800;
const RESIZE_MODE_DEBOUNCE_MS = 180;

let cachedMode: ScrollMode | null = null;
let resizeModeTimer = 0;
const activeRoots = new Set<HTMLElement>();

const pendingTasks = new Set<UpdateTask>();
let batchRafId = 0;

const flushUpdates = () => {
  batchRafId = 0;
  const batch = Array.from(pendingTasks);
  pendingTasks.clear();

  for (const task of batch) task.read();

  let needCornerRead = false;
  for (const task of batch) {
    if (task.write()) needCornerRead = true;
  }

  if (needCornerRead) {
    for (const task of batch) task.readCorner();
  }

  for (const task of batch) task.writeThumb();
};

const enqueueUpdate = (task: UpdateTask) => {
  pendingTasks.add(task);
  if (!batchRafId) {
    batchRafId = window.requestAnimationFrame(flushUpdates);
  }
};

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
    if (root.dataset.sbMode !== next) {
      root.dataset.sbMode = next;
    }
  }
};

const scheduleSyncAllModes = () => {
  window.clearTimeout(resizeModeTimer);
  resizeModeTimer = window.setTimeout(syncAllModes, RESIZE_MODE_DEBOUNCE_MS);
};

const isTouchOnly = (): boolean =>
  window.matchMedia("(hover: none) and (pointer: coarse)").matches;

const prefersReducedMotion = (): boolean =>
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

const mountOne = (root: HTMLElement, touchOnly: boolean) => {
  if (root.dataset.saMounted === "1") return;
  const viewport = root.querySelector<HTMLElement>(".sa-viewport");
  if (!viewport) return;
  root.dataset.saMounted = "1";

  const axes = (root.dataset.scrollAxes as ScrollAxes | undefined) ?? "both";
  const useX = axes === "x" || axes === "both";
  const useY = axes === "y" || axes === "both";

  root.dataset.sbMode = cachedMode!;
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
    return { bar, thumb, fadeTimer: 0, hasOverflow: false, isScrolling: false };
  };

  const barY = !touchOnly && useY ? makeBar("y") : null;
  const barX = !touchOnly && useX ? makeBar("x") : null;
  const metrics: Record<ScrollAxis, AxisMetrics> = {
    x: { maxScroll: 0, maxPos: 0 },
    y: { maxScroll: 0, maxPos: 0 },
  };

  const snapY: AxisSnapshot = { client: 0, scroll: 0, pos: 0, trackLen: 0, overflow: false, maxScroll: 0 };
  const snapX: AxisSnapshot = { client: 0, scroll: 0, pos: 0, trackLen: 0, overflow: false, maxScroll: 0 };

  let prevHasY = "";
  let prevHasX = "";
  let prevCanTop = "";
  let prevCanBottom = "";
  let prevCanLeft = "";
  let prevCanRight = "";
  let prevThumbH = -1;
  let prevThumbW = -1;
  let prevOffsetY = -1;
  let prevOffsetX = -1;
  let cornerDirtyY = false;
  let cornerDirtyX = false;
  let needsWake = false;

  const wake = (ui: BarRefs | null) => {
    if (!ui || !ui.hasOverflow) return;
    if (!ui.isScrolling) {
      ui.isScrolling = true;
      ui.bar.classList.add("is-scrolling");
    }
    window.clearTimeout(ui.fadeTimer);
    ui.fadeTimer = window.setTimeout(() => {
      ui.isScrolling = false;
      ui.bar.classList.remove("is-scrolling");
    }, OVERLAY_FADE_MS);
  };

  const readAxis = (isY: boolean, ui: BarRefs | null, out: AxisSnapshot) => {
    const client = isY ? viewport.clientHeight : viewport.clientWidth;
    const scroll = isY ? viewport.scrollHeight : viewport.scrollWidth;
    const pos = isY ? viewport.scrollTop : viewport.scrollLeft;
    const overflow = client > 0 && scroll - client > 1.5;
    out.client = client;
    out.scroll = scroll;
    out.pos = pos;
    out.overflow = overflow;
    out.maxScroll = overflow ? Math.max(1, scroll - client) : 0;
    out.trackLen = overflow && ui ? (isY ? ui.bar.clientHeight : ui.bar.clientWidth) : 0;
  };

  const writeThumbAxis = (isY: boolean, ui: BarRefs | null, snap: AxisSnapshot) => {
    if (!ui || !snap.overflow || snap.trackLen <= 0) return;
    const rawThumb = (snap.client / snap.scroll) * snap.trackLen;
    const maxThumb = Math.max(MIN_THUMB_PX, Math.floor(snap.trackLen * MAX_THUMB_RATIO));
    const thumbLen = Math.max(MIN_THUMB_PX, Math.min(maxThumb, Math.round(rawThumb)));
    const maxPos = Math.max(0, snap.trackLen - thumbLen);
    const ratio = Math.max(0, Math.min(1, snap.pos / snap.maxScroll));
    const offset = Math.round(ratio * maxPos);

    const axis: ScrollAxis = isY ? "y" : "x";
    metrics[axis].maxScroll = snap.maxScroll;
    metrics[axis].maxPos = maxPos;

    if (isY) {
      if (thumbLen !== prevThumbH) {
        prevThumbH = thumbLen;
        ui.thumb.style.height = `${thumbLen}px`;
      }
      if (offset !== prevOffsetY) {
        prevOffsetY = offset;
        ui.thumb.style.transform = `translateY(${offset}px)`;
      }
    } else {
      if (thumbLen !== prevThumbW) {
        prevThumbW = thumbLen;
        ui.thumb.style.width = `${thumbLen}px`;
      }
      if (offset !== prevOffsetX) {
        prevOffsetX = offset;
        ui.thumb.style.transform = `translateX(${offset}px)`;
      }
    }
  };

  const task: UpdateTask = {
    read: () => {
      if (useY) readAxis(true, barY, snapY);
      if (useX) readAxis(false, barX, snapX);
    },
    write: () => {
      const prevHasYWas1 = prevHasY === "1";
      const prevHasXWas1 = prevHasX === "1";

      if (useY) {
        const nextHasY = snapY.overflow ? "1" : "0";
        if (nextHasY !== prevHasY) {
          prevHasY = nextHasY;
          root.dataset.hasY = nextHasY;
          if (barY) {
            barY.hasOverflow = snapY.overflow;
            barY.bar.classList.toggle("has-overflow", snapY.overflow);
          }
        }
        const nextCanTop = snapY.overflow && snapY.pos > 2 ? "1" : "0";
        const nextCanBottom = snapY.overflow && snapY.pos < snapY.maxScroll - 2 ? "1" : "0";
        if (nextCanTop !== prevCanTop) {
          prevCanTop = nextCanTop;
          root.dataset.canTop = nextCanTop;
        }
        if (nextCanBottom !== prevCanBottom) {
          prevCanBottom = nextCanBottom;
          root.dataset.canBottom = nextCanBottom;
        }
        if (!snapY.overflow) {
          metrics.y.maxScroll = 0;
          metrics.y.maxPos = 0;
        }
      }

      if (useX) {
        const nextHasX = snapX.overflow ? "1" : "0";
        if (nextHasX !== prevHasX) {
          prevHasX = nextHasX;
          root.dataset.hasX = nextHasX;
          if (barX) {
            barX.hasOverflow = snapX.overflow;
            barX.bar.classList.toggle("has-overflow", snapX.overflow);
          }
        }
        const nextCanLeft = snapX.overflow && snapX.pos > 2 ? "1" : "0";
        const nextCanRight = snapX.overflow && snapX.pos < snapX.maxScroll - 2 ? "1" : "0";
        if (nextCanLeft !== prevCanLeft) {
          prevCanLeft = nextCanLeft;
          root.dataset.canLeft = nextCanLeft;
        }
        if (nextCanRight !== prevCanRight) {
          prevCanRight = nextCanRight;
          root.dataset.canRight = nextCanRight;
        }
        if (!snapX.overflow) {
          metrics.x.maxScroll = 0;
          metrics.x.maxPos = 0;
        }
      }

      if (needsWake) {
        needsWake = false;
        wake(barY);
        wake(barX);
      }

      // Corner clearance rules shrink the perpendicular bar only when the other axis toggles overflow.
      cornerDirtyY = Boolean(barY && barX && snapY.overflow && prevHasXWas1 !== (prevHasX === "1"));
      cornerDirtyX = Boolean(barY && barX && snapX.overflow && prevHasYWas1 !== (prevHasY === "1"));
      return cornerDirtyY || cornerDirtyX;
    },
    readCorner: () => {
      if (cornerDirtyY && barY) {
        snapY.trackLen = barY.bar.clientHeight;
        cornerDirtyY = false;
      }
      if (cornerDirtyX && barX) {
        snapX.trackLen = barX.bar.clientWidth;
        cornerDirtyX = false;
      }
    },
    writeThumb: () => {
      if (useY) writeThumbAxis(true, barY, snapY);
      if (useX) writeThumbAxis(false, barX, snapX);
    },
  };

  const scheduleUpdate = () => enqueueUpdate(task);

  viewport.addEventListener(
    "scroll",
    () => {
      needsWake = true;
      scheduleUpdate();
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
  if (cachedMode === null) {
    cachedMode = detectSystemScrollbarMode();
  }
  const touchOnly = isTouchOnly();
  for (const root of roots) {
    mountOne(root, touchOnly);
  }
  if (!globalListenersBound) {
    globalListenersBound = true;
    // Re-probe scrollbar mode on focus/resize so macOS users plugging in a mouse stay in sync.
    window.addEventListener("focus", syncAllModes, { passive: true });
    window.addEventListener("resize", scheduleSyncAllModes, { passive: true });
  }
};
