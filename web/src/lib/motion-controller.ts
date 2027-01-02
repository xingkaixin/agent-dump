export interface MotionControllerOptions {
  /** Whether to pause/resume active callbacks based on viewport intersection. */
  observeVisibility?: boolean;
  /** IntersectionObserver threshold when observeVisibility is true. */
  threshold?: number;
  /** Called when motion should actively run (playing && inView). */
  onStart?: () => void;
  /** Called when motion should stop (paused or out of view). */
  onStop?: (reason: "pause" | "hidden") => void;
  /** Called whenever the logical playing/paused state changes. */
  onStateChange?: (playing: boolean, source: "init" | "user" | "system") => void;
}

export interface MotionController {
  isPlaying: () => boolean;
  isActive: () => boolean;
  play: (source?: "user" | "system") => void;
  pause: (source?: "user" | "system") => void;
  toggle: () => void;
}

export const prefersReducedMotion = (): boolean =>
  typeof window !== "undefined" &&
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

export const createMotionController = (
  root: HTMLElement,
  options: MotionControllerOptions = {},
): MotionController => {
  const {
    observeVisibility = true,
    threshold = 0.1,
    onStart,
    onStop,
    onStateChange,
  } = options;

  const toggleBtn = root.querySelector<HTMLButtonElement>("[data-motion-toggle]");
  const labelEl = toggleBtn?.querySelector<HTMLElement>("[data-motion-label]") ?? null;
  const pauseIcon = toggleBtn?.querySelector<HTMLElement>('[data-motion-icon="pause"]') ?? null;
  const playIcon = toggleBtn?.querySelector<HTMLElement>('[data-motion-icon="play"]') ?? null;

  let playing = !prefersReducedMotion();
  let userOverride = false;
  let inView = !observeVisibility;
  let active = false;

  const syncDom = () => {
    const nextState = playing && inView ? "playing" : "paused";
    if (root.dataset.motionState !== nextState) {
      root.dataset.motionState = nextState;
    }
    if (playing && userOverride) {
      root.dataset.motionOverride = "user";
    } else {
      delete root.dataset.motionOverride;
    }
    if (!toggleBtn) return;
    const text = playing
      ? (toggleBtn.dataset.pauseLabel ?? "Pause")
      : (toggleBtn.dataset.playLabel ?? "Play");
    const aria = playing
      ? (toggleBtn.dataset.pauseAria ?? text)
      : (toggleBtn.dataset.playAria ?? text);
    toggleBtn.setAttribute("aria-label", aria);
    if (labelEl) labelEl.textContent = text;
    if (pauseIcon) pauseIcon.hidden = !playing;
    if (playIcon) playIcon.hidden = playing;
  };

  const syncActive = (stopReason: "pause" | "hidden" = "pause") => {
    const shouldBeActive = playing && inView;
    if (shouldBeActive && !active) {
      active = true;
      onStart?.();
    } else if (!shouldBeActive && active) {
      active = false;
      onStop?.(stopReason);
    }
  };

  const setPlaying = (next: boolean, source: "init" | "user" | "system") => {
    const changed = playing !== next;
    playing = next;
    if (next && source === "user") {
      userOverride = true;
      inView = true;
    } else if (!next) {
      userOverride = false;
    }
    syncDom();
    if (changed || source === "init") {
      onStateChange?.(playing, source);
    }
    syncActive("pause");
  };

  const play = (source: "user" | "system" = "user") => setPlaying(true, source);
  const pause = (source: "user" | "system" = "user") => setPlaying(false, source);
  const toggle = () => {
    if (playing) pause("user");
    else play("user");
  };

  toggleBtn?.addEventListener("click", toggle);

  // Sync initial DOM state before setting up IntersectionObserver.
  syncDom();
  onStateChange?.(playing, "init");

  if (observeVisibility && "IntersectionObserver" in window) {
    const io = new IntersectionObserver(
      (entries) => {
        const visible = Boolean(entries[entries.length - 1]?.isIntersecting);
        if (visible === inView) return;
        inView = visible;
        syncDom();
        syncActive(visible ? "pause" : "hidden");
      },
      { threshold },
    );
    io.observe(root);
  } else {
    inView = true;
    syncDom();
    syncActive("pause");
  }

  return {
    isPlaying: () => playing,
    isActive: () => active,
    play,
    pause,
    toggle,
  };
};

export const observeAmbientMotion = (
  selector = "[data-ambient-motion]",
): void => {
  if (prefersReducedMotion() || !("IntersectionObserver" in window)) return;
  const targets = document.querySelectorAll<HTMLElement>(selector);
  if (!targets.length) return;
  for (const el of targets) {
    el.dataset.ambientMotion = "paused";
  }
  const io = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        const el = entry.target as HTMLElement;
        const next = entry.isIntersecting ? "running" : "paused";
        if (el.dataset.ambientMotion !== next) {
          el.dataset.ambientMotion = next;
        }
      }
    },
    { threshold: 0 },
  );
  for (const el of targets) io.observe(el);
};
