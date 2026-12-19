export type SoundCue =
  | "keycap"
  | "tab"
  | "copyOk"
  | "tuiStep"
  | "tuiPane"
  | "tuiToggle"
  | "tuiConfirm"
  | "tuiBoundary"
  | "theme"
  | "soundReady";

const STORAGE_KEY = "agent-dump-sound";
const MASTER_GAIN = 0.34;
const MIN_CUE_INTERVAL_MS = 24;

let ctx: AudioContext | null = null;
let masterGain: GainNode | null = null;
let whiteBuf: AudioBuffer | null = null;
let pinkBuf: AudioBuffer | null = null;
const lastFired = new Map<SoundCue, number>();

const prefersReducedMotion = (): boolean =>
  typeof window !== "undefined" &&
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

export const isSoundEnabled = (): boolean => {
  if (typeof window === "undefined") return false;
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === "on") return true;
    if (stored === "off") return false;
  } catch {
    /* storage unavailable */
  }
  return !prefersReducedMotion();
};

export const syncSoundToggle = (button: HTMLButtonElement): void => {
  const enabled = isSoundEnabled();
  const label = enabled
    ? (button.dataset.muteLabel ?? "Mute sound effects")
    : (button.dataset.unmuteLabel ?? "Enable sound effects");
  button.setAttribute("aria-pressed", String(enabled));
  button.setAttribute("aria-label", label);
  button.setAttribute("title", label);
};

export const setSoundEnabled = (enabled: boolean): void => {
  if (typeof document === "undefined") return;
  const value = enabled ? "on" : "off";
  document.documentElement.setAttribute("data-sound", value);
  try {
    localStorage.setItem(STORAGE_KEY, value);
  } catch {
    /* storage unavailable */
  }
  if (masterGain && ctx) {
    masterGain.gain.setTargetAtTime(enabled ? MASTER_GAIN : 0, ctx.currentTime, 0.01);
  }
  document
    .querySelectorAll<HTMLButtonElement>("[data-sound-toggle]")
    .forEach(syncSoundToggle);
};

const buildNoiseBuffers = (audioCtx: AudioContext) => {
  const length = Math.floor(audioCtx.sampleRate * 0.09);
  whiteBuf = audioCtx.createBuffer(1, length, audioCtx.sampleRate);
  pinkBuf = audioCtx.createBuffer(1, length, audioCtx.sampleRate);
  const w = whiteBuf.getChannelData(0);
  const p = pinkBuf.getChannelData(0);
  let b0 = 0;
  let b1 = 0;
  let b2 = 0;
  for (let i = 0; i < length; i++) {
    const raw = Math.random() * 2 - 1;
    w[i] = raw;
    b0 = 0.997 * b0 + raw * 0.029;
    b1 = 0.985 * b1 + raw * 0.032;
    b2 = 0.95 * b2 + raw * 0.048;
    p[i] = (b0 + b1 + b2 + raw * 0.12) * 1.4;
  }
};

const ensureAudio = (): AudioContext | null => {
  if (typeof window === "undefined") return null;
  if (!ctx) {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return null;
    ctx = new AudioCtx();

    masterGain = ctx.createGain();
    masterGain.gain.value = MASTER_GAIN;

    const highpass = ctx.createBiquadFilter();
    highpass.type = "highpass";
    highpass.frequency.value = 32;

    const compressor = ctx.createDynamicsCompressor();
    compressor.threshold.value = -14;
    compressor.knee.value = 12;
    compressor.ratio.value = 4;
    compressor.attack.value = 0.002;
    compressor.release.value = 0.06;

    masterGain.connect(highpass);
    highpass.connect(compressor);
    compressor.connect(ctx.destination);

    buildNoiseBuffers(ctx);
  }
  if (ctx.state === "suspended") {
    ctx.resume().catch(() => {});
  }
  return ctx;
};

interface NoiseOpts {
  freqStart: number;
  freqEnd?: number;
  q?: number;
  dur: number;
  gain: number;
  pink?: boolean;
}

const noiseBurst = (audioCtx: AudioContext, t: number, opts: NoiseOpts) => {
  if (!masterGain) return;
  const src = audioCtx.createBufferSource();
  src.buffer = opts.pink ? pinkBuf : whiteBuf;

  const filter = audioCtx.createBiquadFilter();
  filter.type = "bandpass";
  filter.Q.value = opts.q ?? 2.4;
  filter.frequency.setValueAtTime(opts.freqStart, t);
  if (opts.freqEnd) {
    filter.frequency.exponentialRampToValueAtTime(Math.max(40, opts.freqEnd), t + opts.dur);
  }

  const gain = audioCtx.createGain();
  gain.gain.setValueAtTime(0.0001, t);
  gain.gain.linearRampToValueAtTime(Math.max(0.0002, opts.gain), t + 0.0015);
  gain.gain.exponentialRampToValueAtTime(0.0001, t + opts.dur);

  src.connect(filter);
  filter.connect(gain);
  gain.connect(masterGain);

  src.start(t);
  src.stop(t + opts.dur + 0.01);
};

interface ToneOpts {
  wave?: OscillatorType;
  freqStart: number;
  freqEnd?: number;
  pitchDur?: number;
  dur: number;
  gain: number;
  lp?: number;
}

const tonePulse = (audioCtx: AudioContext, t: number, opts: ToneOpts) => {
  if (!masterGain) return;
  const osc = audioCtx.createOscillator();
  osc.type = opts.wave ?? "sine";
  osc.frequency.setValueAtTime(opts.freqStart, t);
  if (opts.freqEnd) {
    osc.frequency.exponentialRampToValueAtTime(
      Math.max(30, opts.freqEnd),
      t + (opts.pitchDur ?? opts.dur),
    );
  }

  let out: AudioNode = osc;
  if (opts.lp) {
    const lp = audioCtx.createBiquadFilter();
    lp.type = "lowpass";
    lp.frequency.setValueAtTime(opts.lp, t);
    osc.connect(lp);
    out = lp;
  }

  const gain = audioCtx.createGain();
  gain.gain.setValueAtTime(0.0001, t);
  gain.gain.linearRampToValueAtTime(Math.max(0.0002, opts.gain), t + 0.002);
  gain.gain.exponentialRampToValueAtTime(0.0001, t + opts.dur);

  out.connect(gain);
  gain.connect(masterGain);

  osc.start(t);
  osc.stop(t + opts.dur + 0.015);
};

export const playSound = (cue: SoundCue, variant = ""): void => {
  if (!isSoundEnabled()) return;

  const now = performance.now();
  const prev = lastFired.get(cue) ?? 0;
  if (now - prev < MIN_CUE_INTERVAL_MS) return;
  lastFired.set(cue, now);

  try {
    const audioCtx = ensureAudio();
    if (!audioCtx) return;

    const t = audioCtx.currentTime + 0.002;
    const jitter = 0.97 + Math.random() * 0.06;

    switch (cue) {
      case "keycap":
        noiseBurst(audioCtx, t, {
          freqStart: 1850 * jitter,
          freqEnd: 900,
          q: 2.1,
          dur: 0.014,
          gain: 0.24,
        });
        tonePulse(audioCtx, t, {
          wave: "triangle",
          freqStart: 195 * jitter,
          freqEnd: 64,
          pitchDur: 0.022,
          dur: 0.029,
          gain: 0.44,
          lp: 950,
        });
        break;

      case "tab":
        noiseBurst(audioCtx, t, {
          freqStart: 2600 * jitter,
          q: 3.2,
          dur: 0.01,
          gain: 0.17,
        });
        tonePulse(audioCtx, t, {
          freqStart: 640 * jitter,
          freqEnd: 340,
          pitchDur: 0.017,
          dur: 0.022,
          gain: 0.18,
        });
        break;

      case "copyOk":
        noiseBurst(audioCtx, t, {
          freqStart: 2800,
          q: 3.0,
          dur: 0.01,
          gain: 0.14,
        });
        tonePulse(audioCtx, t, {
          freqStart: 587.33,
          dur: 0.04,
          gain: 0.17,
        });
        tonePulse(audioCtx, t + 0.032, {
          freqStart: 880,
          dur: 0.052,
          gain: 0.19,
          lp: 4200,
        });
        break;

      case "tuiStep": {
        const dir = variant === "up" ? 1.05 : 0.96;
        noiseBurst(audioCtx, t, {
          freqStart: 2250 * dir * jitter,
          q: 3.6,
          dur: 0.0085,
          gain: 0.16,
        });
        tonePulse(audioCtx, t, {
          freqStart: 480 * dir * jitter,
          freqEnd: 215 * dir,
          pitchDur: 0.013,
          dur: 0.018,
          gain: 0.16,
        });
        break;
      }

      case "tuiPane": {
        const toBody = variant !== "list";
        noiseBurst(audioCtx, t, {
          freqStart: toBody ? 1600 : 2200,
          freqEnd: toBody ? 2400 : 1400,
          q: 2.5,
          dur: 0.016,
          gain: 0.12,
        });
        tonePulse(audioCtx, t, {
          freqStart: toBody ? 360 : 490,
          freqEnd: toBody ? 520 : 310,
          dur: 0.03,
          gain: 0.17,
        });
        break;
      }

      case "tuiToggle": {
        const on = variant !== "off";
        noiseBurst(audioCtx, t, {
          freqStart: on ? 2700 : 1900,
          q: 3.0,
          dur: 0.01,
          gain: 0.15,
        });
        tonePulse(audioCtx, t, {
          wave: "triangle",
          freqStart: on ? 410 : 560,
          freqEnd: on ? 650 : 330,
          dur: 0.032,
          gain: 0.18,
          lp: 4200,
        });
        break;
      }

      case "tuiConfirm":
        noiseBurst(audioCtx, t, {
          freqStart: 2400,
          q: 2.8,
          dur: 0.01,
          gain: 0.15,
        });
        tonePulse(audioCtx, t, {
          wave: "triangle",
          freqStart: 493.88,
          dur: 0.032,
          gain: 0.16,
          lp: 2200,
        });
        tonePulse(audioCtx, t + 0.028, {
          freqStart: 739.99,
          dur: 0.044,
          gain: 0.18,
        });
        break;

      case "tuiBoundary":
        tonePulse(audioCtx, t, {
          freqStart: 148,
          freqEnd: 82,
          dur: 0.024,
          gain: 0.28,
          lp: 420,
        });
        tonePulse(audioCtx, t + 0.022, {
          freqStart: 118,
          freqEnd: 70,
          dur: 0.026,
          gain: 0.24,
          lp: 380,
        });
        break;

      case "theme": {
        const toDark = variant !== "light";
        noiseBurst(audioCtx, t, {
          pink: true,
          freqStart: toDark ? 1800 : 1100,
          freqEnd: toDark ? 700 : 2500,
          q: 1.4,
          dur: 0.024,
          gain: 0.15,
        });
        tonePulse(audioCtx, t, {
          freqStart: toDark ? 620 : 340,
          freqEnd: toDark ? 250 : 740,
          dur: 0.056,
          gain: 0.2,
          lp: toDark ? 1200 : 4200,
        });
        break;
      }

      case "soundReady":
        tonePulse(audioCtx, t, {
          freqStart: 440,
          dur: 0.03,
          gain: 0.15,
        });
        tonePulse(audioCtx, t + 0.026, {
          freqStart: 659.25,
          dur: 0.04,
          gain: 0.17,
        });
        break;
    }
  } catch {
    /* ignore Web Audio unavailability */
  }
};
